//! `kiku-cli`: file transcription and one-shot translation without the desktop UI.
//!
//! `transcribe` reads a 16 kHz mono s16 WAV and calls [`kiku_speech::transcribe_file_pcm`]
//! with either a sherpa-onnx CTC model or [`kiku_ai::ApiSegmentTranscriber`]. Speaker
//! labels, when enabled, come from the local CAM++ embedder and are not stored or sent.
//! Progress is written to stderr; the transcript goes to stdout or `--out`.
//! `realtime` feeds audio on the wall clock into the same caption pipeline as the app (local CTC,
//! or with `--engine api` the streaming cloud recognizer).
//! `tts` synthesizes a phrase with the TTS settings and writes the audio file.
//! `translate` takes an optional glossary (`--glossary` / `--hint`), and `extract` reads
//! pre-meeting materials locally and asks the summary provider for their terms.

#![recursion_limit = "256"]

mod args;
mod commands;
mod config;
mod error;
mod local;
mod minutes;
mod output;
mod realtime;
mod wav;

pub use args::Cli;
pub use error::CliError;

use args::{Command, RealtimeEngine, TranscribeMode};
use commands::{TranscribeJob, parse_hints, resolve_transcribe_language, run_extract, run_test_api, run_transcribe, run_translate, run_tts};
use config::{
    ASR_DEFAULTS, ProcessEnv, SUMMARY_DEFAULTS, TRANSLATION_DEFAULTS, TTS_DEFAULTS, language_or, load_app_snapshot, resolve_api,
    resolve_layout, speakers_enabled,
};
use config::ApiOverride;
use kiku_ai::Glossary;
use kiku_config::api::Feature;

/// Sets the Windows console to UTF-8 so Japanese transcripts are readable.
/// A pipe is unaffected: the process still writes UTF-8 bytes.
pub fn enable_utf8_stdio() {
    #[cfg(windows)]
    unsafe {
        // No pointers are passed. Failure leaves the previous code page in place.
        windows_sys::Win32::System::Console::SetConsoleOutputCP(65001);
        windows_sys::Win32::System::Console::SetConsoleCP(65001);
    }
}

pub async fn execute(cli: Cli) -> Result<(), CliError> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf));
    let layout = resolve_layout(&cli.path_flags(), exe_dir.as_deref(), |path| path.is_dir());
    if cli.provider.is_some() && !cli.use_app_settings {
        return Err(CliError::new("--provider 需要和 --use-app-settings 一起使用。"));
    }
    let app = if cli.use_app_settings {
        Some(load_app_snapshot(cli.provider.as_deref()).map_err(CliError::new)?)
    } else {
        None
    };
    let app_api = |f: Feature| {
        let api = app.as_ref().and_then(|s| s.feature(f));
        if let Some(api) = api {
            eprintln!("kiku-cli: {} 使用服务商「{}」", f.as_str(), api.provider);
        }
        api
    };
    if app.as_ref().is_some_and(|snapshot| snapshot.first_launch) {
        eprintln!("kiku-cli: 未找到 settings.json，使用内置默认值（仍可用参数和环境变量覆盖）。");
    }
    let env = ProcessEnv::capture();
    let asr_flags = cli.asr_override();
    let translation_flags = cli.translation_override();
    let summary_flags = cli.summary_override();
    let cli_tts = cli.tts_override(match &cli.command {
        Command::Tts { voice, .. } => voice.clone(),
        _ => None,
    });
    let hotwords = cli.local_hotwords();
    let models = local::LocalModels {
        model_dir: layout.model_dir.clone(),
        ja_model: layout.model.clone(),
        ja_tokens: layout.tokens.clone(),
    };
    match cli.command {
        Command::Transcribe {
            wav,
            mode,
            language,
            speakers,
            no_speakers,
            format,
            out,
        } => {
            let api = resolve_api(
                &asr_flags,
                &env.asr,
                app_api(Feature::Asr),
                ASR_DEFAULTS,
            )
            .map_err(CliError::new)?;
            let app_language = app.as_ref().map(|s| match mode {
                TranscribeMode::Local => s.local_recognition_language.as_str(),
                TranscribeMode::Api => s.recognition_language.as_str(),
            });
            run_transcribe(TranscribeJob {
                wav,
                mode,
                language: resolve_transcribe_language(mode, language_or(language.as_deref(), app_language, "ja")),
                speakers: speakers_enabled(
                    speakers,
                    no_speakers,
                    app.as_ref().map(|s| s.speaker_labels),
                ),
                format,
                out,
                runtime_dir: layout.runtime_dir,
                models,
                vad: layout.vad,
                speaker_model: layout.speaker_model,
                hotwords,
                api,
            })
            .await
        }
        Command::TestApi { language } => {
            let api = resolve_api(
                &asr_flags,
                &env.asr,
                app_api(Feature::Asr),
                ASR_DEFAULTS,
            )
            .map_err(CliError::new)?;
            let language = language_or(
                language.as_deref(),
                app.as_ref().map(|s| s.recognition_language.as_str()),
                "ja",
            );
            run_test_api(&api, &language).await
        }
        Command::Realtime {
            input,
            engine,
            language,
            seconds,
            reference,
            ffmpeg,
            out,
            speakers,
            no_speakers,
        } => {
            let stream = match engine {
                RealtimeEngine::Local => None,
                RealtimeEngine::Api => {
                    let snapshot = app.as_ref().ok_or_else(|| CliError::new("--engine api 需要 --use-app-settings。"))?;
                    let app_stream = snapshot
                        .asr_stream
                        .as_ref()
                        .ok_or_else(|| CliError::new("语音识别的服务商没有流式识别（目前只有阿里云百炼）。"))?;
                    eprintln!("kiku-cli: 流式识别使用服务商「{}」，模型 {}", app_stream.provider, app_stream.model);
                    let api = resolve_api(&asr_flags, &env.asr, Some(app_stream), ASR_DEFAULTS).map_err(CliError::new)?;
                    Some(realtime::StreamApi { settings: api.to_shared("auto", "zh"), keys: api.key_source(), model: api.model.clone() })
                }
            };
            let app_language = app.as_ref().map(|s| match engine {
                RealtimeEngine::Local => s.local_recognition_language.as_str(),
                RealtimeEngine::Api => s.recognition_language.as_str(),
            });
            let language = language_or(language.as_deref(), app_language, "ja");
            realtime::run(realtime::RealtimeJob {
                input,
                language: match engine {
                    RealtimeEngine::Local => kiku_core::local_language(&language).into(),
                    RealtimeEngine::Api => kiku_core::language_tag(&language),
                },
                stream,
                seconds,
                reference,
                ffmpeg,
                out,
                speakers: speakers || !no_speakers,
                runtime_dir: layout.runtime_dir,
                models,
                vad: layout.vad,
                speaker_model: layout.speaker_model,
                hotwords,
            })
            .await
        }
        Command::Minutes { transcript, out, from, to, language, meeting_type, summary_model, fast_model, no_final, trace } => {
            let snapshot = app.as_ref().ok_or_else(|| CliError::new("minutes 需要 --use-app-settings。"))?;
            let app_summary = app_api(Feature::Summary).ok_or_else(|| CliError::new("桌面版没有配置会议要点（纪要）API。"))?;
            let preset = app_summary.preset.clone();
            let api = resolve_api(&ApiOverride::default(), &ApiOverride::default(), Some(app_summary), SUMMARY_DEFAULTS).map_err(CliError::new)?;
            if let Some(e) = &api.config_error {
                return Err(CliError::new(e.clone()));
            }
            let model = summary_model.unwrap_or_else(|| api.model.clone());
            let fast_model = fast_model.unwrap_or_else(|| kiku_config::api::minutes_fast_model(&preset, &model));
            let language = language
                .or_else(|| snapshot.summary_output_language.clone())
                .unwrap_or_else(|| kiku_core::ui_target_language(&snapshot.ui_language).to_string());
            let client = kiku_ai::ChatClient::new(api.to_shared("auto", &language), api.key_source());
            minutes::run(
                minutes::MinutesRun { transcript, out, from, to, language, meeting_type, model, fast_model, no_final, trace },
                client,
            )
            .await
        }
        Command::Tts { text, out, voice } => {
            let api = resolve_api(&cli_tts, &env.tts, app_api(Feature::Tts), TTS_DEFAULTS).map_err(CliError::new)?;
            let _ = voice; // already applied through `tts_override`
            run_tts(&api, &text, &out).await
        }
        Command::Translate { text, from, to, glossary, hint } => {
            let api = resolve_api(
                &translation_flags,
                &env.translation,
                app_api(Feature::Translation),
                TRANSLATION_DEFAULTS,
            )
            .map_err(CliError::new)?;
            let app_from = app.as_ref().map(|s| s.recognition_language.as_str()).filter(|s| !kiku_core::is_auto_language(s));
            let from = language_or(from.as_deref(), app_from, "ja");
            let app_to = app.as_ref().map(|s| kiku_core::ui_target_language(&s.ui_language).to_string());
            let to = language_or(to.as_deref(), app_to.as_deref(), "zh");
            let corrections = parse_hints(&hint)?;
            run_translate(&api, &text, &from, &to, Glossary::new(glossary, corrections)).await
        }
        Command::Extract { files, text_only, json } => {
            let api = resolve_api(
                &summary_flags,
                &env.summary,
                app_api(Feature::Summary),
                SUMMARY_DEFAULTS,
            )
            .map_err(CliError::new)?;
            run_extract(&api, &files, text_only, json).await
        }
    }
}
