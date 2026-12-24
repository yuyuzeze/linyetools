#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api_settings;
mod audio_tools;
mod commands;
mod host;
mod i18n;
mod logging;
mod materials;
mod minutes;
mod search;
#[cfg(test)]
mod smoke;
mod state;
mod tray;
mod views;
mod voice;
mod voice_memory;
mod voice_setup;

use state::AppState;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

#[derive(Debug)]
struct StartupError(String);
impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StartupError {}

/// The app folder: `appsettings.json`, `logs`, `models`, and the default `Meetings` output live here.
/// It is the executable's folder (portable layout), except inside a macOS `.app` bundle, whose
/// `Contents/MacOS` is read-only once signed: there it is `~/Library/Application Support/KikuCaption`.
fn app_base_dir() -> std::path::PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(std::path::PathBuf::from))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    #[cfg(target_os = "macos")]
    if exe_dir.ends_with("Contents/MacOS") {
        let dir = kiku_config::user_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    exe_dir
}

/// `--version`, and `--self-check`: loads the sherpa-onnx runtime the app would use (inside a
/// `.app`, the one in `Contents/Frameworks`) and reports it, without opening a window. Packaging
/// runs it on the signed bundle to prove the bundled libraries load under its signature.
fn command_line_mode() -> Option<i32> {
    let arg = std::env::args().nth(1)?;
    let version = env!("CARGO_PKG_VERSION");
    match arg.as_str() {
        "--version" => {
            println!("KikuCaption {version}");
            Some(0)
        }
        "--self-check" => {
            let dir = kiku_sherpa::SherpaRuntime::app_dir(&app_base_dir());
            match kiku_sherpa::SherpaRuntime::load(&dir) {
                Ok(rt) => {
                    println!(
                        "KikuCaption {version}: sherpa-onnx {} (onnxruntime {}) from {}",
                        rt.version(),
                        rt.onnxruntime_version(),
                        dir.display()
                    );
                    Some(0)
                }
                Err(e) => {
                    eprintln!("KikuCaption {version}: {e}");
                    Some(1)
                }
            }
        }
        _ => None,
    }
}

fn main() {
    if let Some(code) = command_line_mode() {
        std::process::exit(code);
    }
    let base = app_base_dir();
    let retention = kiku_config::AppConfig::load(&base.join("appsettings.json"))
        .map(|c| c.storage.log_retention_days)
        .unwrap_or(14);
    logging::init(&base, retention);

    tauri::Builder::default()
        // Push-to-talk hotkeys are registered from Rust (voice.rs) only while the feature is on.
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(move |app| {
            // The translation queue spawns tokio tasks, so state must be built inside Tauri's runtime
            // (setup itself runs on the main thread outside any runtime context).
            let state = tauri::async_runtime::block_on(async { AppState::open(&base) })
                .map_err(|e| -> Box<dyn std::error::Error> { StartupError(e).into() })?;
            let _ = state.app.set(app.handle().clone());
            app.manage(state);
            app.manage(voice::VoiceRuntime::default());
            app.manage(minutes::MinutesRuntime::default());
            minutes::install(app.handle());
            tray::install(app.handle())?;
            // Not on the main thread: hotkey registration waits for the event loop.
            let voice_app = app.handle().clone();
            tauri::async_runtime::spawn(async move { voice::auto_start(&voice_app).await });
            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                handle.state::<AppState>().recover_on_startup()
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == commands::OVERLAY {
                // The ✕ button closes the window. Emit even if that close did not go through
                // `hide_overlay`, so the home-page toggle does not stay on "隐藏浮窗".
                if let WindowEvent::Destroyed = event {
                    let app = window.app_handle();
                    let _ = app.emit("overlay-visible", false);
                    tray::sync(app);
                }
                return;
            }
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::Resized(_) = event {
                // Minimizing always hides to the tray (the tray restores it).
                if window.is_minimized().unwrap_or(false) {
                    let _ = window.hide();
                }
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if window.state::<AppState>().settings().close_to_tray {
                    let _ = window.hide();
                } else {
                    // Exit the whole app (overlay and playback windows included); a running
                    // meeting is stopped first in the ExitRequested handler.
                    window.app_handle().exit(0);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            commands::get_settings,
            commands::save_settings,
            commands::list_dictionaries,
            commands::save_dictionary,
            commands::activate_dictionary,
            commands::delete_dictionary,
            commands::active_dictionary,
            commands::restore_dictionaries,
            api_settings::api_config,
            api_settings::save_api_provider,
            api_settings::delete_api_provider,
            api_settings::clear_api_provider_key,
            api_settings::save_api_features,
            api_settings::test_api_provider,
            api_settings::test_api_feature,
            commands::environment,
            commands::model_status,
            commands::download_model,
            commands::cancel_download,
            commands::capture_previews,
            commands::audio_devices,
            commands::meter_start,
            commands::meter_level,
            commands::meter_stop,
            commands::meeting_start,
            commands::meeting_stop,
            commands::set_live_translation,
            commands::recent_meetings,
            commands::meeting_detail,
            search::search_meetings,
            commands::delete_meeting,
            commands::open_path,
            commands::get_speaker_names,
            commands::set_speaker_names,
            commands::set_segment_speaker,
            commands::delete_segment,
            commands::list_voiceprints,
            commands::rename_voiceprint,
            commands::delete_voiceprint,
            commands::delete_all_voiceprints,
            commands::overlay_visible,
            commands::show_overlay,
            commands::hide_overlay,
            commands::set_click_through,
            commands::open_playback,
            minutes::minutes_get,
            minutes::minutes_generate,
            minutes::minutes_set_type,
            minutes::minutes_add_term,
            materials::materials_read_file,
            materials::materials_extract_terms,
            materials::materials_preview,
            materials::materials_parse_lines,
            materials::materials_pick_files,
            commands::wav_capture_start,
            commands::wav_capture_status,
            commands::wav_capture_stop,
            commands::recognize_wav,
            voice_setup::voice_setup_status,
            voice_setup::voice_install_vbcable,
            voice_setup::voice_set_installed,
            voice_setup::render_devices,
            voice::voice_enable,
            voice::voice_disable,
            voice::voice_reload,
            voice::voice_status,
            voice::voice_test,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build KikuCaption")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                // Best effort: the process is ending; devices and hotkeys go with it anyway.
                voice::shutdown(app);
            }
            if let RunEvent::ExitRequested { api, .. } = event {
                let state = app.state::<AppState>();
                if host::live_session_id(&state).is_some() {
                    // Finish the meeting (recording, exports) before the process ends.
                    api.prevent_exit();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let state = app.state::<AppState>();
                        let _ = host::stop(&state, &app).await;
                        app.exit(0);
                    });
                }
            }
        });
}
