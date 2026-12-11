#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod host;
mod i18n;
mod logging;
mod state;

use state::AppState;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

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
            let lang = state.settings.lock().unwrap_or_else(|p| p.into_inner()).ui_language.clone();
            app.manage(state);
            build_tray(app.handle(), &lang)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                let close_to_tray = state.settings.lock().unwrap_or_else(|p| p.into_inner()).close_to_tray;
                if close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_version,
            commands::session_state,
            commands::get_settings,
            commands::save_settings,
            commands::list_dictionaries,
            commands::save_dictionary,
            commands::activate_dictionary,
            commands::delete_dictionary,
            commands::key_status,
            commands::save_api_key,
            commands::clear_api_key,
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
            commands::show_overlay,
            commands::hide_overlay,
            commands::set_click_through,
            commands::open_playback,
            commands::summary_stats,
            commands::summary_generate,
            commands::correct_meeting,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run KikuCaption");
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
                    let _ = window.set_focus();
                }
            }
            "overlay" => {
                if let Some(window) = app.get_webview_window("overlay") {
                    let _ = window.show();
                }
            }
            "start" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    let _ = host::start(&state, &app).await;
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
                let _ = window.set_focus();
            }
        }
    })
    .build(app)?;
    Ok(())
}
