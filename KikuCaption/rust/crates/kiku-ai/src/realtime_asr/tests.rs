//! Protocol tests and an end-to-end run of the streaming caption pipeline against a local
//! WebSocket server that speaks the realtime ASR protocol in manual mode. The mock server turns
//! every 100 ms (1600 samples) of a non-zero value into one character (1 あ, 2 い, 3 。, 4 、);
//! the last two characters of an item are the provisional `stash`.

use super::*;
use crate::chat::{ApiSettings, FnKeySource};
use kiku_speech::{
    CaptionEvent, CaptionPipelineState, SpeechOptions, SpeechOptionsProvider, SpeechSegment, StreamOptions, StreamingApiPipeline,
    VadFactory, VoiceActivityDetector,
};
use std::collections::VecDeque;
use std::sync::{Mutex, RwLock};

#[test]
fn session_update_is_manual_mode() {
    let u = session_update("ja");
    assert_eq!(u["type"], "session.update");
    assert!(u["session"]["turn_detection"].is_null());
    assert!(u["session"].as_object().unwrap().contains_key("turn_detection"), "null must be sent, not omitted");
    assert_eq!(u["session"]["input_audio_transcription"], json!({ "language": "ja" }));
    assert_eq!(u["session"]["sample_rate"], 16000);
    assert_eq!(u["session"]["input_audio_format"], "pcm");
    assert_eq!(session_update("auto")["session"]["input_audio_transcription"], json!({}));
    let a = append_event(&[1, -1]);
    assert_eq!(a["audio"], base64::engine::general_purpose::STANDARD.encode([1u8, 0, 0xFF, 0xFF]));
}

#[test]
fn server_events_parse() {
    // Shapes from a recorded session (manual mode has no item_id on text events).
    let text = r#"{"event_id":"e1","type":"conversation.item.input_audio_transcription.text","content_index":0,"text":"今日は","stash":"いい","language":"ja","emotion":"neutral"}"#;
    assert_eq!(parse_server_event(text), ServerEvent::Text { text: "今日は".into(), stash: "いい".into() });
    let done = r#"{"type":"conversation.item.input_audio_transcription.completed","content_index":0,"transcript":"今日はいい天気。","usage":{"duration":8}}"#;
    assert_eq!(parse_server_event(done), ServerEvent::Completed("今日はいい天気。".into()));
    assert_eq!(parse_server_event(r#"{"type":"session.finished"}"#), ServerEvent::Finished);
    assert_eq!(parse_server_event(r#"{"type":"input_audio_buffer.committed"}"#), ServerEvent::Other);
    let err = r#"{"type":"error","error":{"type":"invalid_request_error","code":"invalid_value","message":"secret text"}}"#;
    assert_eq!(parse_server_event(err), ServerEvent::Error("invalid_value".into()));
    assert_eq!(parse_server_event(r#"{"type":"error","error":{"code":"has spaces"}}"#), ServerEvent::Error("error".into()));
    assert_eq!(parse_server_event("nope"), ServerEvent::Error("bad_json".into()));
    let failed = r#"{"type":"conversation.item.input_audio_transcription.failed","error":{"code":"Audio.Invalid"}}"#;
    assert_eq!(parse_server_event(failed), ServerEvent::ItemFailed("Audio.Invalid".into()));
}

#[test]
fn error_codes_map_to_retry_classes() {
    assert!(kiku_speech::is_permanent_stream_error(&server_error("InvalidApiKey").code));
    assert!(kiku_speech::is_permanent_stream_error(&server_error("AccessDenied").code));
    assert_eq!(server_error("ModelNotFound").code, "config");
    let throttled = server_error("Throttling.RateQuota");
    assert!(!kiku_speech::is_permanent_stream_error(&throttled.code));
    assert_eq!(close_error(Some(CloseCode::Invalid)).code, "rate_limited");
}

// ----- mock server ---------------------------------------------------------------------------

#[derive(Default)]
struct ServerLog {
    /// Client event types per connection, `append` collapsed to `append:<first sample>`.
    connections: Vec<Vec<String>>,
    auth: Vec<String>,
    languages: Vec<Value>,
}

fn ch(v: i16) -> char {
    match v.unsigned_abs() {
        1 => 'あ',
        2 => 'い',
        3 => '。',
        4 => '、',
        _ => 'x',
    }
}

/// Serves connections until the test ends. The first connection closes abruptly after
/// `drop_after` appends (when set).
async fn mock_server(drop_after: Option<usize>) -> (String, Arc<Mutex<ServerLog>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/api-ws/v1/realtime?model=qwen3-asr-flash-realtime", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(ServerLog::default()));
    let shared = log.clone();
    tokio::spawn(async move {
        let mut index = 0usize;
        while let Ok((tcp, _)) = listener.accept().await {
            let log = shared.clone();
            let drop_here = if index == 0 { drop_after } else { None };
            index += 1;
            tokio::spawn(serve(tcp, log, drop_here));
        }
    });
    (url, log)
}

async fn serve(tcp: tokio::net::TcpStream, log: Arc<Mutex<ServerLog>>, drop_after: Option<usize>) {
    let auth = Arc::new(Mutex::new(String::new()));
    let a = auth.clone();
    let mut ws = tokio_tungstenite::accept_hdr_async(tcp, move |req: &tungstenite::handshake::server::Request, resp| {
        *a.lock().unwrap() = req.headers().get("Authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        Ok(resp)
    })
    .await
    .unwrap();
    let conn = {
        let mut l = log.lock().unwrap();
        l.auth.push(auth.lock().unwrap().clone());
        l.connections.push(Vec::new());
        l.connections.len() - 1
    };
    let say = |v: Value| Message::Text(v.to_string().into());
    ws.send(say(json!({ "type": "session.created", "session": {} }))).await.unwrap();
    let mut chars = String::new();
    let mut acc = 0usize;
    let mut appends = 0usize;
    let mut item_audio = false;
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap();
        let kind = v["type"].as_str().unwrap().to_string();
        match kind.as_str() {
            "session.update" => {
                log.lock().unwrap().languages.push(v["session"]["input_audio_transcription"].clone());
                assert!(v["session"]["turn_detection"].is_null());
                log.lock().unwrap().connections[conn].push(kind);
                ws.send(say(json!({ "type": "session.updated", "session": {} }))).await.unwrap();
            }
            "input_audio_buffer.append" => {
                let bytes = base64::engine::general_purpose::STANDARD.decode(v["audio"].as_str().unwrap()).unwrap();
                let pcm: Vec<i16> = bytes.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                log.lock().unwrap().connections[conn].push(format!("append:{}", pcm[0]));
                appends += 1;
                if drop_after.is_some_and(|n| appends >= n) {
                    return; // abrupt: no close frame
                }
                item_audio = true;
                let before = chars.chars().count();
                for s in pcm {
                    if s != 0 {
                        acc += 1;
                        if acc == 1600 {
                            chars.push(ch(s));
                            acc = 0;
                        }
                    }
                }
                let n = chars.chars().count();
                if n != before {
                    let split = chars.char_indices().nth(n.saturating_sub(2)).map_or(chars.len(), |(b, _)| b);
                    let ev = json!({ "type": "conversation.item.input_audio_transcription.text", "text": &chars[..split], "stash": &chars[split..] });
                    ws.send(say(ev)).await.unwrap();
                }
            }
            "input_audio_buffer.commit" | "session.finish" => {
                log.lock().unwrap().connections[conn].push(kind.clone());
                if kind == "input_audio_buffer.commit" {
                    ws.send(say(json!({ "type": "input_audio_buffer.committed" }))).await.unwrap();
                }
                if item_audio {
                    let ev = json!({ "type": "conversation.item.input_audio_transcription.completed", "transcript": std::mem::take(&mut chars) });
                    ws.send(say(ev)).await.unwrap();
                    acc = 0;
                    item_audio = false;
                }
                if kind == "session.finish" {
                    ws.send(say(json!({ "type": "session.finished" }))).await.unwrap();
                    let _ = ws.close(None).await;
                    return;
                }
            }
            _ => {}
        }
    }
}

fn recognizer(url: &str) -> RealtimeAsr {
    let settings = ApiSettings { endpoint: url.into(), ..ApiSettings::default() };
    RealtimeAsr::new(Arc::new(RwLock::new(settings)), Arc::new(FnKeySource::new(|| Ok("test-key".to_string())))).allow_insecure()
}

#[tokio::test]
async fn one_connection_partials_commit_and_finish() {
    let (url, log) = mock_server(None).await;
    let asr = recognizer(&url);
    let mut conn = asr.connect(&TranscribeContext { language: "zh".into(), ..TranscribeContext::default() }).await.unwrap();
    // 4 chunks sent as 20 ms pieces: the client batches them into 100 ms appends.
    let pcm: Vec<i16> = [1i16, 2, 1, 3].iter().flat_map(|&v| std::iter::repeat_n(v, 1600)).collect();
    for piece in pcm.chunks(320) {
        conn.commands.send(StreamCommand::Audio(piece.to_vec())).unwrap();
    }
    conn.commands.send(StreamCommand::Commit).unwrap();
    conn.commands.send(StreamCommand::Finish).unwrap();
    let mut got = Vec::new();
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), conn.events.recv()).await.expect("no hang") {
        got.push(ev.unwrap());
    }
    assert_eq!(got.last(), Some(&StreamEvent::Finished));
    assert!(got.contains(&StreamEvent::Partial { text: "あい".into(), stash: "あ。".into() }));
    assert!(got.contains(&StreamEvent::Completed { transcript: "あいあ。".into() }));
    let l = log.lock().unwrap();
    assert_eq!(l.auth, ["Bearer test-key"]);
    assert_eq!(l.languages, [json!({ "language": "zh" })]);
    let c = &l.connections[0];
    assert_eq!(c.iter().filter(|k| k.starts_with("append")).count(), 4, "100 ms messages");
    assert_eq!(&c[c.len() - 2..], ["input_audio_buffer.commit", "session.finish"]);
}

#[tokio::test]
async fn bad_settings_fail_before_connecting() {
    let asr = RealtimeAsr::new(
        Arc::new(RwLock::new(ApiSettings { endpoint: "https://x.example".into(), ..ApiSettings::default() })),
        Arc::new(FnKeySource::new(|| Ok("k".to_string()))),
    );
    let e = asr.connect(&TranscribeContext::default()).await.err().unwrap();
    assert_eq!(e.code, "config");
    let asr = RealtimeAsr::new(
        Arc::new(RwLock::new(ApiSettings { config_error: Some("未配置".into()), ..ApiSettings::default() })),
        Arc::new(FnKeySource::new(|| Ok("k".to_string()))),
    );
    assert_eq!(asr.connect(&TranscribeContext::default()).await.err().unwrap().message, "未配置");
}

/// Non-zero samples are speech; a segment closes at the first zero.
struct ThresholdVad {
    pos: u64,
    current: Option<SpeechSegment>,
    ready: VecDeque<SpeechSegment>,
}

impl VoiceActivityDetector for ThresholdVad {
    fn accept(&mut self, samples: &[f32]) {
        for &s in samples {
            if s != 0.0 {
                let start = Duration::from_micros(self.pos * 1_000_000 / 16_000);
                self.current.get_or_insert_with(|| SpeechSegment { start, samples: Vec::new() }).samples.push(s);
            } else if let Some(seg) = self.current.take() {
                self.ready.push_back(seg);
            }
            self.pos += 1;
        }
    }
    fn flush(&mut self) {
        if let Some(seg) = self.current.take() {
            self.ready.push_back(seg);
        }
    }
    fn pop(&mut self) -> Option<SpeechSegment> {
        self.ready.pop_front()
    }
    fn is_speech(&self) -> bool {
        self.current.is_some()
    }
}

async fn caption(url: &str, parts: Vec<Vec<i16>>) -> Vec<CaptionEvent> {
    let vad: VadFactory = Arc::new(|| Ok(Box::new(ThresholdVad { pos: 0, current: None, ready: VecDeque::new() }) as Box<dyn VoiceActivityDetector>));
    let options = StreamOptions { commit_min_item: Duration::from_secs(1), ..StreamOptions::default() };
    let pipeline = StreamingApiPipeline::new(Arc::new(recognizer(url)), vad, SpeechOptionsProvider::new(SpeechOptions::default())).with_options(options);
    let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4096);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let session = pipeline.start(rx, "ja", ev_tx).await.unwrap();
    for part in parts {
        for chunk in part.chunks(320) {
            tx.send(Ok(chunk.to_vec().into())).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    session.stop().await;
    drop(tx);
    let mut events = Vec::new();
    while let Some(e) = ev_rx.recv().await {
        events.push(e);
    }
    events
}

fn speech(values: &[i16]) -> Vec<i16> {
    values.iter().flat_map(|&v| std::iter::repeat_n(v, 1600)).collect()
}

fn finals(events: &[CaptionEvent]) -> Vec<String> {
    events.iter().filter_map(|e| if let CaptionEvent::Final { text, .. } = e { Some(text.clone()) } else { None }).collect()
}

#[tokio::test]
async fn pipeline_over_websocket_punctuation_pause_and_stop() {
    let (url, log) = mock_server(None).await;
    let events = caption(
        &url,
        vec![speech(&[1, 1, 2, 2, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]), vec![0; 16_000], speech(&[2, 2, 2, 2, 2, 2])],
    )
    .await;
    assert_eq!(finals(&events), ["ああいい。", "ああああああああああ", "いいいいいい"]);
    assert!(events.iter().any(|e| matches!(e, CaptionEvent::Partial { stable_text, .. } if !stable_text.is_empty())));
    assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
    let l = log.lock().unwrap();
    assert_eq!(l.connections.len(), 1);
    let c = &l.connections[0];
    // the pause committed the first item; stop committed (or finished) the second
    assert!(c.iter().filter(|k| *k == "input_audio_buffer.commit").count() >= 1);
    assert_eq!(c.last().unwrap(), "session.finish");
}

#[tokio::test]
async fn pipeline_reconnects_and_replays_after_a_drop() {
    // The first connection dies after 8 appends: "ああいい。" (5 chunks) was already emitted.
    let (url, log) = mock_server(Some(8)).await;
    let events = caption(&url, vec![speech(&[1, 1, 2, 2, 3, 2, 1, 2, 1, 2, 3])]).await;
    let f = finals(&events);
    assert_eq!(f.concat(), "ああいい。いあいあい。", "{f:?}");
    assert_eq!(f[0], "ああいい。");
    assert!(!events.iter().any(|e| matches!(e, CaptionEvent::SegmentFailed { .. })));
    let l = log.lock().unwrap();
    assert_eq!(l.connections.len(), 2);
    // the unfinished item is replayed from its start; its emitted sentence is not repeated
    let first_append = l.connections[1].iter().find(|k| k.starts_with("append")).unwrap();
    assert_eq!(first_append, "append:1");
}
