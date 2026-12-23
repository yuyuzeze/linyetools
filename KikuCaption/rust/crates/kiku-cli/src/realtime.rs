//! Real-time-clock latency of the caption pipelines: local (`CaptionEngine::Local`) or streaming
//! cloud recognition (`CaptionEngine::Stream`, `--engine api`).
//!
//! Audio is released on the wall clock the way `SessionMixer` does: 20 ms frames, a 256-slot
//! queue, and a full queue drops the chunk instead of stalling the clock. Local: each closed VAD
//! segment is one final; partials are the open segment re-decoded about once a second.
//! Streaming: finals are sentences cut from the server's confirmed text.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use crate::local::{LocalHotwords, LocalModels, local_transcriber};
use kiku_sherpa::{
    SherpaRuntime, SileroVad, SpeakerEmbedder as SherpaSpeaker, SpeakerEmbedderConfig, VadConfig,
};
use kiku_ai::{KeySource, RealtimeAsr, SharedSettings};
use kiku_speech::{
    CaptionEngine, CaptionEvent, CaptionMetrics, LocalVadOptions, LocalVadPipeline, SpeakerConfig,
    SpeakerEmbedder, SpeechOptions, SpeechOptionsProvider, StreamOptions, StreamingApiPipeline, VadFactory,
    VoiceActivityDetector, read_pcm16_mono,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const SAMPLE_RATE: u32 = 16_000;
/// `kiku_audio` mix frame (`SessionMixer::start(..., 20)`).
const FRAME: Duration = Duration::from_millis(20);
/// `kiku_audio` speech-branch capacity (~5 s of 20 ms frames).
const BRANCH_CAPACITY: usize = 256;

/// The streaming recognizer's settings (`--engine api`).
pub(crate) struct StreamApi {
    pub settings: SharedSettings,
    pub keys: Arc<dyn KeySource>,
    pub model: String,
}

pub(crate) struct RealtimeJob {
    pub input: PathBuf,
    /// `Some`: streaming cloud recognition instead of the local model.
    pub stream: Option<StreamApi>,
    /// `ja`, `en` or `zh`: picks the local model, and is stored on every final.
    pub language: String,
    pub seconds: f64,
    pub reference: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub speakers: bool,
    pub runtime_dir: PathBuf,
    pub models: LocalModels,
    pub vad: PathBuf,
    pub speaker_model: PathBuf,
    pub hotwords: LocalHotwords,
}

struct FeedReport {
    started: Instant,
    file_samples: u64,
    accepted_samples: u64,
    dropped_samples: u64,
    max_queue_chunks: usize,
    max_late: Duration,
}

struct PartialObs {
    /// Wall time since the feeder clock started.
    at: Duration,
}

struct FinalObs {
    at: Duration,
    start: Duration,
    end: Duration,
    text: String,
    speaker: Option<String>,
}

struct LatencyStats {
    n: usize,
    p50: f64,
    p90: f64,
    max: f64,
}

pub(crate) async fn run(job: RealtimeJob) -> Result<(), CliError> {
    if !(job.seconds.is_finite() && job.seconds > 0.0 && job.seconds <= 3_600.0) {
        return Err(CliError::new("--seconds 必须在 (0, 3600] 内。"));
    }
    let model_paths = if job.stream.is_some() {
        Vec::new()
    } else if job.language == "ja" {
        vec![job.models.ja_model.clone(), job.models.ja_tokens.clone()]
    } else {
        let entry = kiku_components::ModelCatalog::local_model_for(&job.language);
        entry.files.iter().map(|f| job.models.model_dir.join(&entry.install_dir).join(&f.name)).collect()
    };
    for path in [&job.runtime_dir, &job.vad].into_iter().chain(&model_paths) {
        if !path.exists() {
            return Err(CliError::new(format!("找不到：{}", path.display())));
        }
    }
    if job.speakers && !job.speaker_model.is_file() {
        return Err(CliError::new(format!("找不到说话人模型：{}", job.speaker_model.display())));
    }
    if let Some(reference) = &job.reference
        && !reference.is_file()
    {
        return Err(CliError::new(format!("找不到对照文本：{}", reference.display())));
    }

    let pcm = load_audio(&job)?;
    let audio_seconds = pcm.len() as f64 / f64::from(SAMPLE_RATE);
    eprintln!(
        "realtime: {:.2} s of audio, language {}, speakers {}",
        audio_seconds,
        job.language,
        if job.speakers { "on" } else { "off" }
    );

    let load_started = Instant::now();
    let loaded = load_engine(&job)?;
    let load_ms = load_started.elapsed().as_millis();
    eprintln!("realtime: loaded sherpa {} in {load_ms} ms (num_threads {NUM_THREADS})", loaded.version);
    if let Some(o) = &loaded.stream_options {
        eprintln!(
            "realtime: streaming commit_min_item {:.1} s, trailing {:.1} s, max_units {}",
            o.commit_min_item.as_secs_f64(),
            o.trailing_silence.as_secs_f64(),
            o.cut.max_units
        );
    }

    let (audio_tx, audio_rx) = mpsc::channel(BRANCH_CAPACITY);
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let running = loaded.engine.start(audio_rx, &job.language, event_tx).await?;
    let (peak_threads, stop_sampler) = spawn_thread_sampler();
    let cpu_before = process_cpu_seconds();
    let started = Instant::now();

    let pcm = Arc::<[i16]>::from(pcm);
    let feed = tokio::spawn(async move { feed_realtime(audio_tx, pcm, started).await });
    let collect = tokio::spawn(async move { collect_events(event_rx, started).await });

    let budget = Duration::from_secs_f64(job.seconds + 180.0);
    let joined = tokio::time::timeout(budget, async move {
        let feed = feed.await.map_err(|e| CliError::new(format!("送音频的任务失败：{e}")))?;
        let events = collect.await.map_err(|e| CliError::new(format!("收集字幕的任务失败：{e}")))?;
        Ok::<_, CliError>((feed, events))
    })
    .await;
    stop_sampler.store(true, Ordering::Relaxed);
    let cpu_seconds = (process_cpu_seconds() - cpu_before).max(0.0);

    let (feed_report, events) = match joined {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            running.stop().await;
            return Err(err);
        }
        Err(_) => {
            running.stop().await;
            return Err(CliError::new(format!("实时测量在 {:.0} s 内没有结束。", budget.as_secs_f64())));
        }
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while !running.is_finished() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let finished = running.is_finished();
    let metrics = running.metrics();
    running.stop().await;

    let (partials, finals, failed) = events;
    if finals.is_empty() {
        return Err(CliError::new("没有 final 字幕。"));
    }
    let report = build_report(
        &job,
        &feed_report,
        &partials,
        &finals,
        &failed,
        &metrics,
        audio_seconds,
        cpu_seconds,
        load_ms,
        peak_threads.load(Ordering::Relaxed),
        finished,
        loaded.version,
    );
    let out = job.out.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("kiku-rt-latency-{}.json", std::process::id())));
    std::fs::write(&out, serde_json::to_vec_pretty(&report).map_err(|e| CliError::new(e.to_string()))?)
        .map_err(|e| CliError::new(format!("无法写入 {}：{e}", out.display())))?;
    if job.reference.is_some() && report.get("score").is_none_or(|score| score.is_null()) {
        eprintln!("realtime: 没有算出 CER（PATH 上没有可用的 Python 3）。");
    }
    eprint_report(&report, &out);
    Ok(())
}

struct Loaded {
    engine: CaptionEngine,
    version: String,
    stream_options: Option<StreamOptions>,
}

/// Streaming options, tunable for measurements: `KIKU_STREAM_COMMIT_MIN` / `KIKU_STREAM_TRAIL`
/// (seconds), `KIKU_STREAM_MAX_UNITS`.
fn stream_options() -> StreamOptions {
    let mut o = StreamOptions::default();
    let secs = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0);
    if let Some(v) = secs("KIKU_STREAM_COMMIT_MIN") {
        o.commit_min_item = Duration::from_secs_f64(v);
    }
    if let Some(v) = secs("KIKU_STREAM_TRAIL") {
        o.trailing_silence = Duration::from_secs_f64(v);
    }
    if let Some(v) = secs("KIKU_STREAM_MAX_UNITS") {
        o.cut.max_units = (v as usize).max(8);
    }
    o
}

fn load_engine(job: &RealtimeJob) -> Result<Loaded, CliError> {
    let runtime = SherpaRuntime::load(&job.runtime_dir)?;
    let version = runtime.version().to_string();
    let vad_model = job.vad.clone();
    let vad_runtime = runtime.clone();
    let silero: VadFactory = Arc::new(move || {
        let detector = SileroVad::new(
            &vad_runtime,
            &VadConfig {
                model: vad_model.clone(),
                threshold: 0.5,
                min_silence_ms: 500,
                min_speech_ms: 250,
                max_speech_seconds: 15.0,
                num_threads: NUM_THREADS,
            },
        )?;
        Ok(Box::new(detector) as Box<dyn VoiceActivityDetector>)
    });
    let speakers = if job.speakers {
        let embedder = SherpaSpeaker::new(
            &runtime,
            &SpeakerEmbedderConfig { model: job.speaker_model.clone(), num_threads: NUM_THREADS },
        )?;
        Some(SpeakerConfig::new(Arc::new(embedder) as Arc<dyn SpeakerEmbedder>))
    } else {
        None
    };
    if let Some(api) = &job.stream {
        // The streaming pipeline cuts sentences from text: no audio splitting.
        let recognizer = Arc::new(RealtimeAsr::new(api.settings.clone(), api.keys.clone()));
        let options = stream_options();
        let provider = SpeechOptionsProvider::new(SpeechOptions::default());
        let mut pipeline = StreamingApiPipeline::new(recognizer, silero, provider).with_options(options.clone());
        if let Some(speakers) = speakers {
            pipeline = pipeline.with_speakers(speakers);
        }
        return Ok(Loaded { engine: CaptionEngine::Stream(pipeline), version, stream_options: Some(options) });
    }
    let transcriber = local_transcriber(&runtime, &job.models, &job.language, &job.hotwords)?;
    let vad = kiku_speech::split_long_speech(silero, crate::commands::split_options());
    let mut pipeline = LocalVadPipeline::new(transcriber, vad).with_options(LocalVadOptions::default());
    if let Some(speakers) = speakers {
        pipeline = pipeline.with_speakers(speakers);
    }
    Ok(Loaded { engine: CaptionEngine::Local(pipeline), version, stream_options: None })
}

fn load_audio(job: &RealtimeJob) -> Result<Vec<i16>, CliError> {
    let limit = (job.seconds * f64::from(SAMPLE_RATE)).round() as usize;
    if let Ok(pcm) = read_pcm16_mono(&job.input) {
        return Ok(trim_samples(pcm, limit));
    }
    let ffmpeg = find_ffmpeg(job.ffmpeg.as_deref())?;
    let wav = std::env::temp_dir().join(format!("kiku-rt-audio-{}.wav", std::process::id()));
    let seconds = format!("{}", job.seconds);
    let output = Command::new(&ffmpeg)
        .args(["-hide_banner", "-y", "-i"])
        .arg(&job.input)
        .args(["-t", &seconds, "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&wav)
        .output()
        .map_err(|e| CliError::new(format!("无法运行 {}：{e}", ffmpeg.display())))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let tail = err.chars().rev().take(500).collect::<String>().chars().rev().collect::<String>();
        return Err(CliError::new(format!("{} 不能把输入转成 16 kHz 单声道 WAV。\n{tail}", ffmpeg.display())));
    }
    let pcm = read_pcm16_mono(&wav).map_err(|e| CliError::new(e.to_string()))?;
    let _ = std::fs::remove_file(&wav);
    Ok(trim_samples(pcm, limit))
}

fn trim_samples(mut pcm: Vec<i16>, limit: usize) -> Vec<i16> {
    if pcm.len() > limit {
        pcm.truncate(limit);
    }
    pcm
}

/// `--ffmpeg` when given (it must exist), else the app's lookup (`kiku_recording::resolve`):
/// `tools/ffmpeg` found by walking up from the working directory, then PATH.
fn find_ffmpeg(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(path) = explicit {
        return if path.is_file() {
            Ok(path.to_path_buf())
        } else {
            Err(CliError::new(format!("找不到 ffmpeg：{}", path.display())))
        };
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    kiku_recording::resolve(None, &cwd)
        .ffmpeg
        .ok_or_else(|| CliError::new("找不到 ffmpeg.exe。16 kHz 单声道 WAV 可以直接作为输入；其他格式请传 --ffmpeg。"))
}

async fn feed_realtime(tx: mpsc::Sender<Result<Arc<[i16]>, String>>, pcm: Arc<[i16]>, started: Instant) -> FeedReport {
    let mut sent = 0usize;
    let mut accepted_samples = 0u64;
    let mut dropped_samples = 0u64;
    let mut max_queue_chunks = 0usize;
    let mut max_late = Duration::ZERO;
    let mut closed = false;
    while sent < pcm.len() && !closed {
        let elapsed = started.elapsed();
        let target = samples_due(elapsed).min(pcm.len());
        if target > sent {
            max_late = max_late.max(elapsed.saturating_sub(samples_to_duration(sent)));
            let chunk: Arc<[i16]> = Arc::from(&pcm[sent..target]);
            let queued = tx.max_capacity().saturating_sub(tx.capacity());
            max_queue_chunks = max_queue_chunks.max(queued);
            let n = (target - sent) as u64;
            match tx.try_send(Ok(chunk)) {
                Ok(()) => accepted_samples += n,
                Err(mpsc::error::TrySendError::Full(_)) => dropped_samples += n,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    dropped_samples += n;
                    closed = true;
                }
            }
            sent = target;
        }
        if sent >= pcm.len() || closed {
            break;
        }
        let next_frame = samples_to_duration(sent) + FRAME;
        let elapsed = started.elapsed();
        if next_frame > elapsed {
            tokio::time::sleep(next_frame - elapsed).await;
        }
    }
    FeedReport { started, file_samples: sent as u64, accepted_samples, dropped_samples, max_queue_chunks, max_late }
}

async fn collect_events(
    mut events: mpsc::UnboundedReceiver<CaptionEvent>,
    started: Instant,
) -> (Vec<PartialObs>, Vec<FinalObs>, Vec<String>) {
    let mut partials = Vec::new();
    let mut finals = Vec::new();
    let mut failed = Vec::new();
    // `KIKU_RT_EVENTS=<file>`: every caption event with its wall time, for analysis (the
    // transcript of the measured file, nothing else).
    let mut dump = std::env::var_os("KIKU_RT_EVENTS").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
    while let Some(event) = events.recv().await {
        let at = Instant::now().saturating_duration_since(started);
        if let Some(out) = dump.as_mut() {
            use std::io::Write as _;
            let line = match &event {
                CaptionEvent::Partial { partial_text, stable_text } => json!({ "t": at.as_secs_f64(), "partial": stable_text, "stash": partial_text }),
                CaptionEvent::Final { text, start, end, reason, speaker, .. } => json!({
                    "t": at.as_secs_f64(), "final": text, "start": start.as_secs_f64(), "end": end.as_secs_f64(),
                    "reason": format!("{reason:?}"), "speaker": speaker,
                }),
                CaptionEvent::SegmentFailed { start, end, code, .. } => json!({ "t": at.as_secs_f64(), "failed": code, "start": start.as_secs_f64(), "end": end.as_secs_f64() }),
                other => json!({ "t": at.as_secs_f64(), "event": format!("{other:?}") }),
            };
            let _ = writeln!(out, "{line}");
        }
        match event {
            CaptionEvent::Partial { partial_text, stable_text } if !partial_text.trim().is_empty() || !stable_text.trim().is_empty() => {
                partials.push(PartialObs { at });
            }
            CaptionEvent::Final { text, start, end, speaker, .. } => {
                finals.push(FinalObs { at, start, end, text, speaker });
            }
            CaptionEvent::SegmentFailed { code, message, .. } => failed.push(format!("{code}: {message}")),
            CaptionEvent::Faulted { message } => failed.push(format!("fault: {message}")),
            _ => {}
        }
    }
    (partials, finals, failed)
}

fn samples_due(elapsed: Duration) -> usize {
    let nanos = elapsed.as_nanos();
    (nanos * u128::from(SAMPLE_RATE) / 1_000_000_000) as usize
}

fn samples_to_duration(samples: usize) -> Duration {
    Duration::from_secs_f64(samples as f64 / f64::from(SAMPLE_RATE))
}

/// Partials that belong to one final. A partial of the next utterance can be emitted before the
/// previous final (finals are one-at-a-time, partials are not), so ownership follows the audio
/// clock, not "whatever arrived before this final".
fn partials_of(
    partials: &[PartialObs],
    start: Duration,
    end: Duration,
    final_at: Duration,
    next_start: Option<Duration>,
) -> Vec<&PartialObs> {
    partials
        .iter()
        .filter(|partial| {
            partial.at + Duration::from_millis(400) >= start
                && next_start.is_none_or(|next| partial.at < next)
                && partial.at <= final_at + Duration::from_millis(30)
                && partial.at <= end + Duration::from_secs(2)
        })
        .collect()
}

fn latency_ms(later: Duration, earlier: Duration) -> f64 {
    later.as_secs_f64() * 1000.0 - earlier.as_secs_f64() * 1000.0
}

fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (p * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.saturating_sub(1).min(sorted.len() - 1)])
}

fn stats(values: &[f64]) -> Option<LatencyStats> {
    Some(LatencyStats {
        n: values.len(),
        p50: percentile(values, 0.50)?,
        p90: percentile(values, 0.90)?,
        max: percentile(values, 1.0)?,
    })
}

fn stats_json(stats: Option<&LatencyStats>) -> Value {
    match stats {
        Some(stats) => json!({ "n": stats.n, "p50": round1(stats.p50), "p90": round1(stats.p90), "max": round1(stats.max) }),
        None => json!({ "n": 0, "p50": null, "p90": null, "max": null }),
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    job: &RealtimeJob,
    feed: &FeedReport,
    partials: &[PartialObs],
    finals: &[FinalObs],
    failed: &[String],
    metrics: &CaptionMetrics,
    audio_seconds: f64,
    cpu_seconds: f64,
    load_ms: u128,
    peak_threads: u32,
    finished: bool,
    sherpa_version: String,
) -> Value {
    let final_ms: Vec<f64> = finals.iter().map(|fin| latency_ms(fin.at, fin.end)).collect();
    let mut first_partial_ms = Vec::new();
    let mut gaps_ms = Vec::new();
    for (index, fin) in finals.iter().enumerate() {
        let next = finals.get(index + 1).map(|item| item.start);
        let mut owned = partials_of(partials, fin.start, fin.end, fin.at, next);
        owned.sort_by_key(|partial| partial.at);
        if let Some(first) = owned.first() {
            first_partial_ms.push(latency_ms(first.at, fin.start));
        }
        for pair in owned.windows(2) {
            gaps_ms.push(latency_ms(pair[1].at, pair[0].at));
        }
    }
    let final_stats = stats(&final_ms);
    let first_stats = stats(&first_partial_ms);
    let gap_stats = stats(&gaps_ms);
    let wall_seconds = feed.started.elapsed().as_secs_f64();
    let tail_seconds = (wall_seconds - audio_seconds).max(0.0);
    let separator = if job.language == "en" { " " } else { "" };
    let hypothesis = finals.iter().map(|fin| fin.text.as_str()).collect::<Vec<_>>().join(separator);
    let score = job.reference.as_ref().and_then(|reference| score_hypothesis(reference, &hypothesis));
    let logical_cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0);
    let samples = finals
        .iter()
        .take(8)
        .map(|fin| {
            json!({
                "start": round1(fin.start.as_secs_f64()),
                "end": round1(fin.end.as_secs_f64()),
                "speaker": fin.speaker,
                "text": fin.text,
                "final_latency_ms": round1(latency_ms(fin.at, fin.end)),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "sherpa": sherpa_version,
        "language": job.language,
        "engine": if job.stream.is_some() { "stream" } else { "local" },
        "model": match &job.stream {
            Some(api) => api.model.clone(),
            None => kiku_components::ModelCatalog::local_model_for(&job.language).component_id,
        },
        "streamed_audio_seconds": round1(metrics.streamed_audio_seconds),
        "connection_count": metrics.connection_count,
        "last_connect_ms": metrics.last_connect_ms,
        "sentence_chars": stats_json(stats(&finals.iter().map(|f| f.text.chars().filter(|c| !c.is_whitespace()).count() as f64).collect::<Vec<_>>()).as_ref()),
        "num_threads": NUM_THREADS,
        "logical_cpus": logical_cpus,
        "peak_process_threads": peak_threads,
        "speakers": job.speakers,
        "load_ms": load_ms,
        "audio_seconds": round1(audio_seconds),
        "wall_seconds": round1(wall_seconds),
        "tail_seconds": round1(tail_seconds),
        "cpu_seconds": round1(cpu_seconds),
        "rtf_cpu": round1(if audio_seconds > 0.0 { cpu_seconds / audio_seconds } else { 0.0 }),
        "finished": finished,
        "final_count": finals.len(),
        "partial_count": partials.len(),
        "final_latency_ms": stats_json(final_stats.as_ref()),
        "first_partial_latency_ms": stats_json(first_stats.as_ref()),
        "partial_interval_ms": stats_json(gap_stats.as_ref()),
        "dropped_samples": feed.dropped_samples,
        "accepted_samples": feed.accepted_samples,
        "file_samples": feed.file_samples,
        "max_queue_chunks": feed.max_queue_chunks,
        "max_feed_late_ms": round1(feed.max_late.as_secs_f64() * 1000.0),
        "pipeline": {
            "final_count": metrics.final_count,
            "partial_count": metrics.partial_count,
            "skipped_cycles": metrics.skipped_cycles,
            "empty_candidate_count": metrics.empty_candidate_count,
            "failed_segment_count": metrics.failed_segment_count,
            "audio_received_seconds": round1(metrics.audio_received_seconds),
            "audio_finalized_seconds": round1(metrics.audio_finalized_seconds),
            "audio_discarded_seconds": round1(metrics.audio_discarded_seconds),
            "pending_audio_seconds": round1(metrics.pending_audio_seconds),
            "queue_depth_ms": metrics.queue_depth_ms,
            "last_inference_ms": metrics.last_inference_ms,
            "mean_pipeline_final_latency_ms": metrics.final_latency_total_ms.checked_div(metrics.final_count).unwrap_or(0),
        },
        "segment_failures": failed,
        "score": score,
        "samples": samples,
        "hypothesis": hypothesis,
        "note": "final 延迟是墙钟上从 VAD 段结束（最后一帧语音）到 Final 事件。Silero 最短静音 500 ms，段在这之前不会闭合。首个 partial 延迟从段起点算。送音频与 SessionMixer 相同：20 ms 一帧、256 槽、满了就丢块。",
    })
}

fn score_hypothesis(reference: &Path, hypothesis: &str) -> Option<Value> {
    if let Some(score) = score_with_bench(reference, hypothesis) {
        return Some(score);
    }
    score_with_python(reference, hypothesis)
}

fn score_with_bench(reference: &Path, hypothesis: &str) -> Option<Value> {
    if reference.file_name().and_then(|name| name.to_str()) != Some("reference_5min.txt") {
        return None;
    }
    let bench = reference.parent()?.parent()?;
    let python = bench.join("common/.venv/Scripts/python.exe");
    let script = bench.join("common/score.py");
    if !python.is_file() || !script.is_file() {
        return None;
    }
    let out = std::env::temp_dir().join(format!("kiku-rt-cer-{}.json", std::process::id()));
    let body = json!({
        "model": "kiku-cli realtime local VAD Parakeet-ja CTC",
        "hypothesis": hypothesis,
    });
    std::fs::write(&out, serde_json::to_vec_pretty(&body).ok()?).ok()?;
    let status = Command::new(python).arg(script).arg(&out).status().ok()?;
    if !status.success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&std::fs::read(&out).ok()?).ok()?;
    Some(value.get("score")?.clone())
}

fn score_with_python(reference: &Path, hypothesis: &str) -> Option<Value> {
    let python = python_bin()?;
    let dir = std::env::temp_dir();
    let script = dir.join(format!("kiku-rt-cer-{}.py", std::process::id()));
    let hyp = dir.join(format!("kiku-rt-hyp-{}.txt", std::process::id()));
    std::fs::write(&script, CER_PY).ok()?;
    std::fs::write(&hyp, hypothesis).ok()?;
    let output = python_command(&python).arg(&script).arg(&hyp).arg(reference).output().ok()?;
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&hyp);
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn python_bin() -> Option<PathBuf> {
    for name in ["py", "python", "python3"] {
        let path = PathBuf::from(name);
        if python_works(&path) {
            return Some(path);
        }
    }
    // `cargo-ucrt.sh` runs inside MSYS, whose PATH often hides the Windows Python.
    let output = Command::new("cmd").args(["/d", "/c", "where", "python"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    for line in text.lines() {
        let path = PathBuf::from(line.trim());
        if path.is_file() && python_works(&path) {
            return Some(path);
        }
    }
    None
}

fn python_works(python: &Path) -> bool {
    python_command(python)
        .arg("-c")
        .arg("import unicodedata,sys; raise SystemExit(0 if sys.version_info>=(3,8) else 1)")
        .output()
        .is_ok_and(|out| out.status.success())
}

fn python_command(python: &Path) -> Command {
    let mut cmd = Command::new(python);
    if python.as_os_str() == "py" {
        cmd.arg("-3");
    }
    cmd
}

const CER_PY: &str = r#"
import json, pathlib, re, sys, unicodedata
def strip_labels(text):
    return "\n".join(re.sub(r"^[^:\uff1a\n]{1,12}[:\uff1a]\s*", "", ln) for ln in text.splitlines())
def norm(text):
    text = unicodedata.normalize("NFKC", text).lower()
    return "".join(ch for ch in text if unicodedata.category(ch)[0] not in "PSZC")
def edit_ops(h, r):
    n, m = len(h), len(r)
    prev = [(j, 0, j, 0) for j in range(m + 1)]
    for i in range(1, n + 1):
        cur = [(i, 0, 0, i)] + [None] * m
        hi = h[i - 1]
        for j in range(1, m + 1):
            a = prev[j - 1]
            sub = (a[0] + (hi != r[j - 1]), a[1] + (hi != r[j - 1]), a[2], a[3])
            b = cur[j - 1]
            dele = (b[0] + 1, b[1], b[2] + 1, b[3])
            c = prev[j]
            ins = (c[0] + 1, c[1], c[2], c[3] + 1)
            cur[j] = min(sub, dele, ins)
        prev = cur
    return prev[m]
hyp = norm(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
ref = norm(strip_labels(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")))
c, s, d, i = edit_ops(hyp, ref)
json.dump({"cer": c / max(1, len(ref)), "sub": s, "del": d, "ins": i, "ref_chars": len(ref), "hyp_chars": len(hyp), "reference": "file"}, sys.stdout)
"#;

fn eprint_report(report: &Value, out: &Path) {
    let fin = &report["final_latency_ms"];
    let first = &report["first_partial_latency_ms"];
    let gap = &report["partial_interval_ms"];
    eprintln!("realtime: results {}", out.display());
    eprintln!(
        "final latency ms  p50 {}  p90 {}  max {}  (n {})",
        fin["p50"], fin["p90"], fin["max"], fin["n"]
    );
    eprintln!(
        "first partial ms  p50 {}  p90 {}  max {}  (n {})",
        first["p50"], first["p90"], first["max"], first["n"]
    );
    eprintln!(
        "partial gap ms    p50 {}  p90 {}  max {}  (n {})",
        gap["p50"], gap["p90"], gap["max"], gap["n"]
    );
    eprintln!(
        "cpu {:.1}s  rtf_cpu {}  wall {}s  tail {}s  threads cfg {} peak {}  dropped_samples {}  max_queue {}  max_late_ms {}",
        report["cpu_seconds"].as_f64().unwrap_or(0.0),
        report["rtf_cpu"],
        report["wall_seconds"],
        report["tail_seconds"],
        report["num_threads"],
        report["peak_process_threads"],
        report["dropped_samples"],
        report["max_queue_chunks"],
        report["max_feed_late_ms"],
    );
    if let Some(score) = report.get("score").filter(|v| !v.is_null()) {
        eprintln!("score {score}");
    }
    eprintln!(
        "pipeline received {}s finalized {}s discarded {}s failed {} skipped_partials {} empty {}",
        report["pipeline"]["audio_received_seconds"],
        report["pipeline"]["audio_finalized_seconds"],
        report["pipeline"]["audio_discarded_seconds"],
        report["pipeline"]["failed_segment_count"],
        report["pipeline"]["skipped_cycles"],
        report["pipeline"]["empty_candidate_count"],
    );
}

fn spawn_thread_sampler() -> (Arc<AtomicU32>, Arc<AtomicBool>) {
    let peak = Arc::new(AtomicU32::new(thread_count()));
    let stop = Arc::new(AtomicBool::new(false));
    let peak_thread = peak.clone();
    let stop_thread = stop.clone();
    std::thread::Builder::new()
        .name("kiku-rt-threads".into())
        .spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                let n = thread_count();
                peak_thread.fetch_max(n, Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .ok();
    (peak, stop)
}

#[cfg(windows)]
fn process_cpu_seconds() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    unsafe {
        let mut created = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut exited = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        if GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) == 0 {
            return 0.0;
        }
        filetime_seconds(kernel) + filetime_seconds(user)
    }
}

#[cfg(windows)]
fn filetime_seconds(time: windows_sys::Win32::Foundation::FILETIME) -> f64 {
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    ticks as f64 / 10_000_000.0
}

#[cfg(windows)]
fn thread_count() -> u32 {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let pid = GetCurrentProcessId();
        let mut count = 0u32;
        if Thread32First(snap, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == pid {
                    count += 1;
                }
                if Thread32Next(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        count
    }
}

#[cfg(target_os = "macos")]
fn process_cpu_seconds() -> f64 {
    // SAFETY: `getrusage` fills a plain C struct we own.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return 0.0;
    }
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1_000_000.0;
    secs(usage.ru_utime) + secs(usage.ru_stime)
}

#[cfg(target_os = "macos")]
fn thread_count() -> u32 {
    // proc_pidinfo(PROC_PIDTASKINFO) on our own pid: pti_threadnum is the live thread count.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: `info` is a correctly sized buffer for PROC_PIDTASKINFO; the call writes at most `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(std::process::id() as libc::c_int, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size)
    };
    if n == size { info.pti_threadnum.max(0) as u32 } else { 0 }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn process_cpu_seconds() -> f64 {
    0.0
}

#[cfg(not(any(windows, target_os = "macos")))]
fn thread_count() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(at_ms: u64) -> PartialObs {
        PartialObs { at: Duration::from_millis(at_ms) }
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let values = [10.0, 20.0, 30.0, 40.0];
        assert_eq!(percentile(&values, 0.50), Some(20.0));
        assert_eq!(percentile(&values, 0.90), Some(40.0));
        assert_eq!(percentile(&values, 1.0), Some(40.0));
        assert_eq!(percentile(&[], 0.50), None);
    }

    #[test]
    fn a_partial_of_the_next_utterance_is_not_charged_to_the_previous_final() {
        let partials = vec![obs(1_000), obs(7_200)];
        let owned = partials_of(
            &partials,
            Duration::from_secs(0),
            Duration::from_secs(5),
            Duration::from_secs(8),
            Some(Duration::from_secs(6)),
        );
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].at, Duration::from_millis(1_000));
        let next = partials_of(
            &partials,
            Duration::from_secs(6),
            Duration::from_secs(9),
            Duration::from_secs(10),
            None,
        );
        assert_eq!(next.len(), 1);
        assert_eq!(latency_ms(next[0].at, Duration::from_secs(6)), 1_200.0);
    }

    #[test]
    fn samples_due_matches_the_sample_rate() {
        assert_eq!(samples_due(Duration::from_millis(20)), 320);
        assert_eq!(samples_due(Duration::from_secs(5)), 80_000);
    }
}
