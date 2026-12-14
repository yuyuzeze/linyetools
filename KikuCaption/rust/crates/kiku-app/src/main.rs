#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_tools;
mod commands;
mod correction;
mod host;
mod i18n;
mod logging;
#[cfg(test)]
mod smoke;
mod state;
mod views;

use state::AppState;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, RunEvent, WindowEvent};

#[derive(Debug)]
struct StartupError(String);
impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StartupError {}

fn main() {
    let base = std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::PathBuf::from)).unwrap_or_else(|| std::path::PathBuf::from("."));
    let retention = kiku_config::AppConfig::load(&base.join("appsettings.json")).map(|c| c.storage.log_retention_days).unwrap_or(14);
    logging::init(&base, retention);

    tauri::Builder::default()
        .setup(move |app| {
            // The translation queue spawns tokio tasks, so state must be built inside Tauri's runtime
            // (setup itself runs on the main thread outside any runtime context).
            let state = tauri::async_runtime::block_on(async { AppState::open(&base) }).map_err(|e| -> Box<dyn std::error::Error> { StartupError(e).into() })?;
            let lang = state.settings().ui_language.clone();
            let _ = state.app.set(app.handle().clone());
            app.manage(state);
            build_tray(app.handle(), &lang)?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || handle.state::<AppState>().recover_on_startup());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::Resized(_) = event {
                // Minimizing hides to the tray when MinimizeToTray is on (the tray restores it).
                if window.is_minimized().unwrap_or(false) && window.state::<AppState>().settings().minimize_to_tray {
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
            commands::app_version,
            commands::session_state,
            commands::get_settings,
            commands::save_settings,
            commands::list_dictionaries,
            commands::save_dictionary,
            commands::activate_dictionary,
            commands::delete_dictionary,
            commands::active_dictionary,
            commands::restore_dictionaries,
            commands::translation_config,
            commands::save_translation_config,
            commands::test_translation,
            commands::key_status,
            commands::save_api_key,
            commands::clear_api_key,
            commands::asr_api_config,
            commands::save_asr_api_config,
            commands::test_asr_api,
            commands::save_asr_api_key,
            commands::clear_asr_api_key,
            commands::environment,
            commands::model_status,
            commands::download_model,
            commands::cancel_download,
            commands::audio_devices,
            commands::meter_start,
            commands::meter_level,
            commands::meter_stop,
            commands::meeting_start,
            commands::meeting_stop,
            commands::preflight,
            commands::set_live_translation,
            commands::recent_meetings,
            commands::meeting_detail,
            commands::delete_meeting,
            commands::open_path,
            commands::overlay_visible,
            commands::overlay_drag,
            commands::show_overlay,
            commands::hide_overlay,
            commands::set_click_through,
            commands::open_playback,
            commands::summary_stats,
            commands::summary_generate,
            commands::correct_meeting,
            commands::correction_running,
            commands::cancel_correction,
            commands::wav_capture_start,
            commands::wav_capture_status,
            commands::wav_capture_stop,
            commands::recognize_wav,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build KikuCaption")
        .run(|app, event| {
            if let RunEvent::ExitRequested { api, .. } = event {
                let state = app.state::<AppState>();
                correction::cancel(&state);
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

fn build_tray(app: &tauri::AppHandle, lang: &str) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", i18n::tray(lang, "Tray.Show"), true, None::<&str>)?;
    let overlay = MenuItem::with_id(app, "overlay", i18n::tray(lang, "Tray.Overlay"), true, None::<&str>)?;
    let start = MenuItem::with_id(app, "start", i18n::tray(lang, "Tray.Start"), true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", i18n::tray(lang, "Tray.Stop"), true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "exit", i18n::tray(lang, "Tray.Exit"), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &overlay, &start, &stop, &exit])?;
    let mut tray = TrayIconBuilder::with_id("main").menu(&menu).tooltip("KikuCaption").on_menu_event(|app, event| {
        match event.id.as_ref() {
            "show" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            }
            "overlay" => {
                if app.get_webview_window("overlay").is_some() {
                    let _ = commands::hide_overlay(app.clone());
                } else {
                    let _ = commands::show_overlay(app.clone(), app.state::<AppState>());
                }
            }
            "start" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    let _ = host::start(&state, &app, None).await;
                });
            }
            "stop" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    let _ = host::stop(&state, &app).await;
                });
            }
            "exit" => app.exit(0),
            _ => {}
        }
    });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.on_tray_icon_event(|tray, event| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let app = tray.app_handle();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }
    })
    .build(app)?;
    Ok(())
}
