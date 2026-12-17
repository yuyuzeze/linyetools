//! The subcommands. Transcription goes through [`kiku_speech::transcribe_file_pcm`];
//! translation goes through [`kiku_ai::Translator`] so the prompt version matches the app.

use crate::args::{OutputFormat, TranscribeMode};
use crate::config::{NUM_THREADS, ResolvedApi};
use crate::error::CliError;
use crate::output::render;
use crate::wav::load_wav;
use kiku_ai::{
    ApiSegmentTranscriber, ApiSettings, AuthMode, ChatClient, FnKeySource, KeySource,
    SharedSettings, TranslationRequest, Translator, TtsClient,
};
use kiku_ai::{prompt_version_for, test_asr_api};
use crate::local::{LocalHotwords, LocalModels, local_transcriber};
use kiku_sherpa::{
    SherpaRuntime, SileroVad, SpeakerEmbedder, SpeakerEmbedderConfig, VadConfig,
};
use kiku_speech::{
    FileBackend, FileProgress, SpeakerConfig, TranscribeContext, VadFactory,
    VoiceActivityDetector, transcribe_file_pcm,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

pub(crate) struct TranscribeJob {
    pub wav: PathBuf,
    pub mode: TranscribeMode,
    pub language: String,
    pub speakers: bool,
    pub format: OutputFormat,
    pub out: Option<PathBuf>,
    pub runtime_dir: PathBuf,
    pub models: LocalModels,
    pub vad: PathBuf,
    pub speaker_model: PathBuf,
    pub hotwords: LocalHotwords,
    pub api: ResolvedApi,
}

/// `auto` is accepted. Local mode has one model per language (`ja`, `en`, `zh`); `auto` and any
/// other value mean `ja` there.
pub(crate) fn resolve_transcribe_language(mode: TranscribeMode, language: String) -> String {
    match mode {
        TranscribeMode::Local => kiku_core::local_language(&language).into(),
        TranscribeMode::Api => language,
    }
}

pub(crate) async fn run_transcribe(job: TranscribeJob) -> Result<(), CliError> {
    let pcm = load_wav(&job.wav)?;
    let started = Instant::now();
    eprintln!("transcribe {} ({})", job.wav.display(), mode_name(job.mode));
    let runtime = SherpaRuntime::load(&job.runtime_dir)?;
    let vad = vad_factory(runtime.clone(), &job.vad);
    let speakers = speaker_config(&runtime, &job)?;
    let backend = backend(&runtime, &job)?;
    let captions = transcribe_file_pcm(
        &pcm,
        vad,
        backend,
        speakers,
        CancellationToken::new(),
        progress_reporter(),
    )
    .await?;
    let text = render(&captions, job.format, &job.language);
    write_output(job.out.as_deref(), &text)?;
    eprintln!(
        "done {} segments in {:.1}s",
        captions.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn mode_name(mode: TranscribeMode) -> &'static str {
    match mode {
        TranscribeMode::Local => "local",
        TranscribeMode::Api => "api",
    }
}

fn vad_factory(runtime: Arc<SherpaRuntime>, model: &Path) -> VadFactory {
    let cfg = VadConfig {
        model: model.to_path_buf(),
        threshold: 0.5,
        min_silence_ms: 500,
        min_speech_ms: 250,
        max_speech_seconds: 15.0,
        num_threads: NUM_THREADS,
    };
    let silero: VadFactory = Arc::new(move || {
        let detector = SileroVad::new(&runtime, &cfg)?;
        Ok(Box::new(detector) as Box<dyn VoiceActivityDetector>)
    });
    kiku_speech::split_long_speech(silero, split_options())
}

/// The desktop app's split lengths. `KIKU_SPLIT_SOFT` / `KIKU_SPLIT_HARD` (seconds; `0` turns
/// splitting off) override them for tuning.
pub(crate) fn split_options() -> kiku_speech::SplitOptions {
    let mut o = kiku_speech::SplitOptions::default();
    let secs = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f64>().ok());
    if let Some(s) = secs("KIKU_SPLIT_SOFT") {
        o.soft = std::time::Duration::from_secs_f64(if s <= 0.0 { 1e6 } else { s });
    }
    if let Some(s) = secs("KIKU_SPLIT_DIP_MS") {
        o.dip = std::time::Duration::from_secs_f64(s / 1000.0);
    }
    if let Some(r) = secs("KIKU_SPLIT_DIP_RATIO") {
        o.dip_ratio = r as f32;
    }
    if let Some(s) = secs("KIKU_SPLIT_HARD") {
        o.hard = std::time::Duration::from_secs_f64(if s <= 0.0 { 1e6 } else { s });
    }
    o
}

fn speaker_config(
    runtime: &Arc<SherpaRuntime>,
    job: &TranscribeJob,
) -> Result<Option<SpeakerConfig>, CliError> {
    if !job.speakers {
        return Ok(None);
    }
    let embedder = SpeakerEmbedder::new(
        runtime,
        &SpeakerEmbedderConfig {
            model: job.speaker_model.clone(),
            num_threads: NUM_THREADS,
        },
    )?;
    Ok(Some(SpeakerConfig::new(
        Arc::new(embedder) as Arc<dyn kiku_speech::SpeakerEmbedder>
    )))
}

fn backend(runtime: &Arc<SherpaRuntime>, job: &TranscribeJob) -> Result<FileBackend, CliError> {
    match job.mode {
        TranscribeMode::Local => Ok(FileBackend::Local(local_transcriber(
            runtime,
            &job.models,
            &job.language,
            &job.hotwords,
        )?)),
        TranscribeMode::Api => {
            let shared = job.api.to_shared(&job.language, "zh");
            let concurrency = shared
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .effective_concurrency();
            Ok(FileBackend::Api {
                transcriber: Arc::new(ApiSegmentTranscriber::new(shared, job.api.key_source())),
                context: TranscribeContext {
                    language: job.language.clone(),
                    ..TranscribeContext::default()
                },
                concurrency,
            })
        }
    }
}

fn progress_reporter() -> FileProgress {
    let last = Arc::new(AtomicU32::new(u32::MAX));
    Arc::new(move |fraction| {
        let pct = (fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        if last.swap(pct, Ordering::Relaxed) != pct {
            eprintln!("progress {pct}%");
        }
    })
}

fn write_output(path: Option<&Path>, text: &str) -> Result<(), CliError> {
    match path {
        Some(path) => std::fs::write(path, text.as_bytes())
            .map_err(|e| CliError::new(format!("无法写入 {}：{e}", path.display()))),
        None => {
            print!("{text}");
            Ok(())
        }
    }
}

pub(crate) async fn run_test_api(api: &ResolvedApi, language: &str) -> Result<(), CliError> {
    let transcriber = ApiSegmentTranscriber::new(api.to_shared(language, "zh"), api.key_source());
    let report = test_asr_api(&transcriber, language).await?;
    println!(
        "ok latency_ms={} transcript_chars={}",
        report.latency.as_millis(),
        report.transcript_chars
    );
    Ok(())
}

pub(crate) async fn run_tts(api: &ResolvedApi, text: &str, out: &Path) -> Result<(), CliError> {
    let client = TtsClient::new(api.to_shared("auto", "auto"), api.key_source());
    let audio = client.synthesize(text).await?;
    std::fs::write(out, &audio.bytes)
        .map_err(|e| CliError::new(format!("无法写入 {}：{e}", out.display())))?;
    println!(
        "ok bytes={} mime={} latency_ms={} out={}",
        audio.bytes.len(),
        audio.mime,
        audio.latency.as_millis(),
        out.display()
    );
    Ok(())
}

pub(crate) async fn run_translate(
    api: &ResolvedApi,
    text: &str,
    from: &str,
    to: &str,
) -> Result<(), CliError> {
    let client = ChatClient::new(api.to_shared(from, to), api.key_source());
    let translated = client
        .translate(&TranslationRequest {
            text: text.to_string(),
            source_language: from.to_string(),
            target_language: to.to_string(),
            model: api.model.clone(),
            prompt_version: prompt_version_for(from, to),
            // One sentence from the command line: no meeting dictionary.
            glossary: Default::default(),
        })
        .await?;
    println!("{translated}");
    Ok(())
}

impl ResolvedApi {
    pub(crate) fn to_shared(&self, source: &str, target: &str) -> SharedSettings {
        Arc::new(RwLock::new(ApiSettings {
            enabled: true,
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            api_version: self.api_version.clone(),
            auth_mode: self.auth_mode,
            header_name: self.header_name.clone(),
            proxy: self.proxy.clone(),
            timeout_seconds: self.timeout_seconds,
            max_retries: self.max_retries,
            max_input_characters: 4000,
            source_language: source.to_string(),
            target_language: target.to_string(),
            max_queue_length: 100,
            max_concurrency: self.max_concurrency.clamp(1, 8) as usize,
            dialect: self.dialect,
            asr_protocol: self.asr_protocol,
            tts_protocol: self.tts_protocol,
            voice: self.voice.clone(),
            config_error: self.config_error.clone(),
        }))
    }

    /// The key is copied into the closure and returned only to the HTTP client.
    /// `AuthMode::None` does not require one.
    pub(crate) fn key_source(&self) -> Arc<dyn KeySource> {
        let key = self.api_key.clone();
        let mode = self.auth_mode;
        Arc::new(FnKeySource::new(move || match mode {
            AuthMode::None => Ok(String::new()),
            _ if key.is_empty() => Err("未配置 API Key。".into()),
            _ => Ok(key.expose().to_string()),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_is_japanese_for_local_and_kept_for_the_api() {
        assert_eq!(resolve_transcribe_language(TranscribeMode::Local, "auto".into()), "ja");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Local, "AUTO".into()), "ja");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Local, "en".into()), "en");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Local, "zh-CN".into()), "zh");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Local, "ko".into()), "ja");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Api, "auto".into()), "auto");
        assert_eq!(resolve_transcribe_language(TranscribeMode::Api, "zh".into()), "zh");
    }
}
