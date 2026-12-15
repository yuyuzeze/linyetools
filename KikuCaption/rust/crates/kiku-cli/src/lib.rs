//! `kiku-cli`: file transcription and one-shot translation without the desktop UI.
//!
//! `transcribe` reads a 16 kHz mono s16 WAV and calls [`kiku_speech::transcribe_file_pcm`]
//! with either a sherpa-onnx CTC model or [`kiku_ai::ApiSegmentTranscriber`]. Speaker
//! labels, when enabled, come from the local CAM++ embedder and are not stored or sent.
//! Progress is written to stderr; the transcript goes to stdout or `--out`.
//! `realtime` feeds audio on the wall clock into the same local caption pipeline as the app.

mod args;
mod commands;
mod config;
mod error;
mod local;
mod output;
mod realtime;
mod wav;

pub use args::Cli;
pub use error::CliError;

use args::{Command, TranscribeMode};
use commands::{TranscribeJob, resolve_transcribe_language, run_test_api, run_transcribe, run_translate};
use config::{
    ASR_DEFAULTS, ProcessEnv, TRANSLATION_DEFAULTS, language_or, load_app_snapshot, resolve_api,
    resolve_layout, speakers_enabled,
};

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
    let app = if cli.use_app_settings {
        Some(load_app_snapshot().map_err(CliError::new)?)
    } else {
        None
    };
    if app.as_ref().is_some_and(|snapshot| snapshot.first_launch) {
        eprintln!("kiku-cli: 未找到 settings.json，使用内置默认值（仍可用参数和环境变量覆盖）。");
    }
    let env = ProcessEnv::capture();
    let asr_flags = cli.asr_override();
    let translation_flags = cli.translation_override();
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
                app.as_ref().map(|s| &s.asr),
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
                app.as_ref().map(|s| &s.asr),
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
            language,
            seconds,
            reference,
            ffmpeg,
            out,
            speakers,
            no_speakers,
        } => {
            let app_language = app.as_ref().map(|s| s.local_recognition_language.as_str());
            realtime::run(realtime::RealtimeJob {
                input,
                language: kiku_core::local_language(&language_or(language.as_deref(), app_language, "ja")).into(),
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
        Command::Translate { text, from, to } => {
            let api = resolve_api(
                &translation_flags,
                &env.translation,
                app.as_ref().map(|s| &s.translation),
                TRANSLATION_DEFAULTS,
            )
            .map_err(CliError::new)?;
            let app_from = app.as_ref().map(|s| s.recognition_language.as_str()).filter(|s| !kiku_core::is_auto_language(s));
            let from = language_or(from.as_deref(), app_from, "ja");
            let app_to = app.as_ref().map(|s| kiku_core::ui_target_language(&s.ui_language).to_string());
            let to = language_or(to.as_deref(), app_to.as_deref(), "zh");
            run_translate(&api, &text, &from, &to).await
        }
    }
}
