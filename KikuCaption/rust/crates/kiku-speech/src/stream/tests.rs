//! Streaming pipeline tests against a scripted recognizer: every 100 ms (1600 samples) of a
//! non-zero value becomes one character (see [`ch`]); zeros are silence. Like the real service it
//! shows a character only [`SERVER_LAG`] of audio after hearing it (all at commit / finish). The
//! last two characters of an item are provisional (`stash`), the rest confirmed (`text`).

use super::*;
use crate::api::tests::ThresholdVad;
use crate::options::SpeechOptions;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

const CHUNK: usize = 1600;

fn ch(v: i16) -> char {
    match v.unsigned_abs() {
        1 => 'あ',
        2 => 'い',
        3 => '。',
        4 => '、',
        5 => 'う',
        _ => 'x',
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    /// First sample value and length of an audio message.
    Audio(i16, usize),
    Commit,
    Finish,
}

#[derive(Default)]
struct Script {
    /// Error codes for the first connect attempts.
    fail_connects: Vec<String>,
    /// The first successful connection drops after this many samples.
    drop_after: Option<u64>,
    /// Delay before each `Completed` (the server is busy meanwhile).
    complete_delay: Duration,
    /// Never answer `Finish`.
    ignore_finish: bool,
    /// The first successful connection goes silent (without closing) after this many samples.
    stall_after: Option<u64>,
    log: Vec<Vec<Seen>>,
}

#[derive(Clone, Default)]
struct Fake {
    script: Arc<Mutex<Script>>,
    attempts: Arc<AtomicUsize>,
}

#[async_trait]
impl StreamingRecognizer for Fake {
    async fn connect(&self, context: &TranscribeContext) -> Result<StreamConnection, SpeechError> {
        assert_eq!(context.language, "ja");
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let (drop_after, stall_after, delay, ignore_finish, index) = {
            let mut s = lock(&self.script);
            if !s.fail_connects.is_empty() {
                let code = s.fail_connects.remove(0);
                return Err(SpeechError::new(code, "scripted failure"));
            }
            let first = s.log.is_empty();
            s.log.push(Vec::new());
            let (drop_after, stall_after) = if first { (s.drop_after, s.stall_after) } else { (None, None) };
            (drop_after, stall_after, s.complete_delay, s.ignore_finish, s.log.len() - 1)
        };
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let script = self.script.clone();
        tokio::spawn(async move {
            let mut chars = String::new();
            // Heard but not shown yet: (char, connection sample after which it is shown).
            let mut heard: VecDeque<(char, u64)> = VecDeque::new();
            let lag = samples(SERVER_LAG);
            let mut acc = 0usize;
            let mut total = 0u64;
            let mut audio_in_item = false;
            while let Some(cmd) = cmd_rx.recv().await {
                let seen = match &cmd {
                    StreamCommand::Audio(p) => Seen::Audio(p[0], p.len()),
                    StreamCommand::Commit => Seen::Commit,
                    StreamCommand::Finish => Seen::Finish,
                };
                lock(&script).log[index].push(seen);
                if stall_after.is_some_and(|n| total >= n) {
                    continue;
                }
                match cmd {
                    StreamCommand::Audio(pcm) => {
                        audio_in_item = true;
                        let before = chars.chars().count();
                        for (i, s) in pcm.iter().enumerate() {
                            if *s != 0 {
                                acc += 1;
                                if acc == CHUNK {
                                    heard.push_back((ch(*s), total + i as u64 + 1 + lag));
                                    acc = 0;
                                }
                            }
                        }
                        total += pcm.len() as u64;
                        while heard.front().is_some_and(|(_, at)| *at <= total) {
                            chars.push(heard.pop_front().unwrap().0);
                        }
                        if drop_after.is_some_and(|n| total >= n) {
                            let _ = ev_tx.send(Err(SpeechError::new("network", "dropped")));
                            return;
                        }
                        let n = chars.chars().count();
                        if n != before {
                            let split = chars.char_indices().nth(n.saturating_sub(2)).map_or(chars.len(), |(b, _)| b);
                            let _ = ev_tx.send(Ok(StreamEvent::Partial { text: chars[..split].into(), stash: chars[split..].into() }));
                        }
                    }
                    StreamCommand::Commit => {
                        chars.extend(heard.drain(..).map(|(c, _)| c));
                        tokio::time::sleep(delay).await;
                        let _ = ev_tx.send(Ok(StreamEvent::Completed { transcript: std::mem::take(&mut chars) }));
                        acc = 0;
                        audio_in_item = false;
                    }
                    StreamCommand::Finish => {
                        chars.extend(heard.drain(..).map(|(c, _)| c));
                        if audio_in_item {
                            tokio::time::sleep(delay).await;
                            let _ = ev_tx.send(Ok(StreamEvent::Completed { transcript: std::mem::take(&mut chars) }));
                        }
                        if ignore_finish {
                            continue;
                        }
                        let _ = ev_tx.send(Ok(StreamEvent::Finished));
                        return;
                    }
                }
            }
        });
        Ok(StreamConnection { commands: cmd_tx, events: ev_rx })
    }
}

fn speech(values: &[i16]) -> Vec<i16> {
    values.iter().flat_map(|&v| std::iter::repeat_n(v, CHUNK)).collect()
}

fn silence(seconds: f64) -> Vec<i16> {
    vec![0; (seconds * 16_000.0) as usize]
}

fn options() -> StreamOptions {
    StreamOptions { commit_min_item: Duration::from_secs(60), cut: CutLimits { min_units: 4, max_units: 20 }, ..StreamOptions::default() }
}

struct Run {
    events: Vec<CaptionEvent>,
    metrics: CaptionMetrics,
}

/// Feeds `parts` in 100 ms chunks (sleeping `pause_after[i]` after part i), then stops.
async fn run(fake: &Fake, opts: StreamOptions, parts: Vec<Vec<i16>>, sleeps: &[(usize, Duration)], speakers: bool) -> Run {
    let mut p = StreamingApiPipeline::new(Arc::new(fake.clone()), ThresholdVad::factory(), SpeechOptionsProvider::new(SpeechOptions::default()))
        .with_options(opts);
    if speakers {
        p = p.with_speakers(SpeakerConfig::new(Arc::new(crate::speaker::tests::SignEmbedder)));
    }
    let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(1024);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let session = p.start(rx, "ja", ev_tx).await.unwrap();
    for (i, part) in parts.into_iter().enumerate() {
        for chunk in part.chunks(CHUNK) {
            tx.send(Ok(chunk.to_vec().into())).await.unwrap();
            tokio::task::yield_now().await;
        }
        if let Some((_, d)) = sleeps.iter().find(|(k, _)| *k == i) {
            tokio::time::sleep(*d).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let metrics = session.metrics();
    session.stop().await;
    drop(tx);
    let mut events = Vec::new();
    while let Some(e) = ev_rx.recv().await {
        events.push(e);
    }
    Run { events, metrics }
}

fn finals(events: &[CaptionEvent]) -> Vec<(String, FinalizeReason)> {
    events
        .iter()
        .filter_map(|e| match e {
            CaptionEvent::Final { text, reason, .. } => Some((text.clone(), *reason)),
            _ => None,
        })
        .collect()
}

fn texts(events: &[CaptionEvent]) -> Vec<String> {
    finals(events).into_iter().map(|(t, _)| t).collect()
}

#[tokio::test(start_paused = true)]
async fn partials_and_punctuation_finals_before_the_item_ends() {
    let fake = Fake::default();
    // あいいあ。 うういあ  (no end) — the first sentence is final while the item is still open.
    let r = run(&fake, options(), vec![speech(&[1, 2, 2, 1, 3, 5, 5, 2, 1, 1, 1])], &[(0, Duration::from_secs(1))], false).await;
    let f = finals(&r.events);
    assert_eq!(f[0], ("あいいあ。".to_string(), FinalizeReason::PunctuationStable));
    assert_eq!(texts(&r.events), ["あいいあ。", "うういあああ"]);
    // the first final came before stop (i.e. before any Commit/Finish)
    let log = lock(&fake.script).log.clone();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].iter().filter(|s| **s == Seen::Finish).count(), 1);
    // partials carry confirmed (stable) and provisional text
    assert!(r.events.iter().any(|e| matches!(e, CaptionEvent::Partial { stable_text, partial_text } if !stable_text.is_empty() && !partial_text.is_empty())));
    assert!(matches!(r.events.first(), Some(CaptionEvent::State(CaptionPipelineState::Starting))));
    assert!(matches!(r.events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
    assert_eq!(r.metrics.final_count, 1);
    // Times follow the audio: the first sentence is the first 5 chunks (0.5 s).
    let ends: Vec<Duration> = r.events.iter().filter_map(|e| if let CaptionEvent::Final { end, .. } = e { Some(*end) } else { None }).collect();
    assert_eq!(ends[0], Duration::from_millis(500));
    assert_eq!((r.metrics.connection_count, r.metrics.streamed_audio_seconds), (1, 1.1));
}

#[tokio::test(start_paused = true)]
async fn long_text_without_punctuation_is_cut_after_a_comma() {
    let fake = Fake::default();
    // 8 chars, 、, then 20 more: the 20-unit limit is reached and the cut goes after 、.
    let mut v = vec![1i16; 8];
    v.push(4);
    v.extend(std::iter::repeat_n(2, 20));
    let r = run(&fake, options(), vec![speech(&v)], &[], false).await;
    let f = finals(&r.events);
    assert_eq!(f[0], ("ああああああああ、".to_string(), FinalizeReason::MaxSentenceLength));
    assert_eq!(texts(&r.events).concat(), "ああああああああ、いいいいいいいいいいいいいいいいいいいい");
}

#[tokio::test(start_paused = true)]
async fn a_pause_commits_the_item_and_silence_is_not_streamed() {
    let fake = Fake::default();
    let opts = StreamOptions { commit_min_item: Duration::from_secs(1), ..options() };
    let first = speech(&[1; 12]);
    let r = run(&fake, opts, vec![first, silence(10.0), speech(&[2; 12]), silence(2.0)], &[(1, Duration::from_millis(500))], false).await;
    assert_eq!(texts(&r.events), ["ああああああああああああ", "いいいいいいいいいいいい"]);
    // committed at the pause, before the second utterance was sent
    let log = lock(&fake.script).log.clone();
    assert_eq!(log.len(), 1, "one connection");
    let commit = log[0].iter().position(|s| *s == Seen::Commit).unwrap();
    let second = log[0].iter().position(|s| matches!(s, Seen::Audio(2, _))).unwrap();
    assert!(commit < second);
    // 2.4 s speech + 2 × 0.8 s tail + preroll (0 for the first) of ~15 s received
    assert!(r.metrics.audio_received_seconds > 14.0);
    assert!(r.metrics.streamed_audio_seconds < 5.5, "{}", r.metrics.streamed_audio_seconds);
    // the preroll of the second utterance is silence before it, not audio sent already
    let sent: usize = log[0].iter().map(|s| if let Seen::Audio(_, n) = s { *n } else { 0 }).sum();
    assert_eq!(sent as f64 / 16_000.0, r.metrics.streamed_audio_seconds);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_connection_replays_the_unfinished_audio() {
    let fake = Fake::default();
    lock(&fake.script).drop_after = Some(11 * CHUNK as u64);
    // あいいあ。 is emitted on the first connection; the drop loses ういう (unconfirmed).
    let r = run(&fake, options(), vec![speech(&[1, 2, 2, 1, 3, 5, 2, 5, 1, 1, 2, 3])], &[], false).await;
    let t = texts(&r.events);
    assert_eq!(t.concat(), "あいいあ。ういうああい。", "{t:?}");
    assert_eq!(t[0], "あいいあ。");
    assert!(!r.events.iter().any(|e| matches!(e, CaptionEvent::SegmentFailed { .. })));
    let log = lock(&fake.script).log.clone();
    assert_eq!(log.len(), 2);
    // The whole unfinished item is sent again; its emitted sentence is not repeated.
    assert!(matches!(log[1][0], Seen::Audio(1, _)), "{:?}", log[1]);
    assert_eq!(t.iter().filter(|s| s.as_str() == "あいいあ。").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_treated_as_a_lost_connection() {
    let fake = Fake::default();
    lock(&fake.script).stall_after = Some(11 * CHUNK as u64);
    let opts = StreamOptions { commit_min_item: Duration::from_secs(1), ..options() };
    let r = run(&fake, opts, vec![speech(&[1, 2, 2, 1, 3, 5, 2, 5, 1, 1, 2, 3]), silence(1.0)], &[(1, Duration::from_secs(20))], false).await;
    let t = texts(&r.events);
    assert_eq!(t.concat(), "あいいあ。ういうああい。", "{t:?}");
    assert_eq!(lock(&fake.script).log.len(), 2, "reconnected after the stall");
    assert!(!r.events.iter().any(|e| matches!(e, CaptionEvent::SegmentFailed { .. })));
}

#[tokio::test(start_paused = true)]
async fn connect_failures_are_retried_then_reported() {
    let fake = Fake::default();
    lock(&fake.script).fail_connects = vec!["network".into(), "rate_limited".into()];
    let r = run(&fake, options(), vec![speech(&[1, 2, 1, 2, 3])], &[(0, Duration::from_secs(3))], false).await;
    assert_eq!(texts(&r.events), ["あいあい。"]);
    assert_eq!(fake.attempts.load(Ordering::SeqCst), 3);

    let fake = Fake::default();
    lock(&fake.script).fail_connects = vec!["auth_401".into(); 10];
    let r = run(&fake, options(), vec![speech(&[1, 2, 1, 2, 3])], &[(0, Duration::from_secs(3))], false).await;
    assert!(texts(&r.events).is_empty());
    assert!(r.events.iter().any(|e| matches!(e, CaptionEvent::SegmentFailed { code, .. } if code == "auth_401")));
    assert!(matches!(r.events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
    assert!(fake.attempts.load(Ordering::SeqCst) <= 2, "a bad key is not hammered");
}

#[tokio::test(start_paused = true)]
async fn rotation_keeps_caption_order_across_connections() {
    let fake = Fake::default();
    lock(&fake.script).complete_delay = Duration::from_secs(2);
    let opts = StreamOptions { rotate_after: Duration::from_secs(1), ..options() };
    let r = run(
        &fake,
        opts,
        vec![speech(&[1; 6]), silence(1.0), speech(&[2; 6]), silence(1.0)],
        &[(0, Duration::from_secs(2))],
        false,
    )
    .await;
    assert_eq!(texts(&r.events), ["ああああああ", "いいいいいい"]);
    assert_eq!(lock(&fake.script).log.len(), 2, "rotated at the pause");
}

#[tokio::test(start_paused = true)]
async fn stop_emits_known_text_when_the_server_does_not_answer() {
    let fake = Fake::default();
    {
        let mut s = lock(&fake.script);
        s.ignore_finish = true;
        s.complete_delay = Duration::from_secs(3600);
    }
    let opts = StreamOptions { stop_timeout: Duration::from_secs(2), ..options() };
    let started = Instant::now();
    let r = run(&fake, opts, vec![speech(&[1, 1, 2, 2, 1, 1, 1, 1, 1, 1])], &[], false).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    // confirmed + stash of the open item: what the server had shown (10 chunks less its lag)
    assert_eq!(texts(&r.events), ["ああいいああ"]);
}

#[tokio::test(start_paused = true)]
async fn captions_are_labelled_by_speaker() {
    let fake = Fake::default();
    // 2 s sentences: long enough to be embedded (MIN_SPEAKER_SEGMENT) after the lag offset.
    let mut a = vec![1i16; 19];
    a.push(3);
    let b: Vec<i16> = a.iter().map(|v| -v).collect();
    let opts = StreamOptions { cut: CutLimits { min_units: 4, max_units: 40 }, ..options() };
    let r = run(&fake, opts, vec![speech(&a), speech(&b), speech(&a)], &[], true).await;
    let labels: Vec<_> = r.events.iter().filter_map(|e| if let CaptionEvent::Final { speaker, .. } = e { speaker.clone() } else { None }).collect();
    assert_eq!(labels, ["S1", "S2", "S1"]);
}

#[test]
fn permanent_errors() {
    assert!(is_permanent_stream_error("auth_401") && is_permanent_stream_error("config"));
    assert!(!is_permanent_stream_error("rate_limited") && !is_permanent_stream_error("network"));
}
