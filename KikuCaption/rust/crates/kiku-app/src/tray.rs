//! Tray menu. Items stay in sync with the session, the overlay window and click-through.
//!
//! Click-through makes the overlay ignore the mouse, including its close button and drag handle.
//! This menu item (and Settings → Subtitles) is the way to turn it off. It defaults to off.

use crate::commands;
use crate::host;
use crate::i18n;
use crate::state::AppState;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

pub struct TrayMenu {
    overlay: MenuItem<Wry>,
    click_through: CheckMenuItem<Wry>,
    start: MenuItem<Wry>,
    stop: MenuItem<Wry>,
}

pub fn install(app: &tauri::AppHandle) -> tauri::Result<()> {
    let lang = app.state::<AppState>().settings().ui_language.clone();
    let show = MenuItem::with_id(app, "show", i18n::tray(&lang, "Tray.Show"), true, None::<&str>)?;
    let overlay = MenuItem::with_id(app, "overlay", i18n::tray(&lang, "Tray.Overlay"), true, None::<&str>)?;
    let click_through = CheckMenuItem::with_id(app, "click-through", i18n::tray(&lang, "Tray.ClickThrough"), true, false, None::<&str>)?;
    let start = MenuItem::with_id(app, "start", i18n::tray(&lang, "Tray.Start"), true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", i18n::tray(&lang, "Tray.Stop"), false, None::<&str>)?;
    let exit = MenuItem::with_id(app, "exit", i18n::tray(&lang, "Tray.Exit"), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &overlay, &click_through, &start, &stop, &exit])?;
    let mut tray = TrayIconBuilder::with_id("main").menu(&menu).tooltip("KikuCaption").on_menu_event(|app, event| {
        match event.id.as_ref() {
            "show" => show_main(app),
            "overlay" => {
                // Window create/close must not run on the UI thread (see `commands::show_overlay`).
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    if app.get_webview_window(commands::OVERLAY).is_some() {
                        let _ = commands::hide_overlay(app).await;
                    } else {
                        let settings = app.state::<AppState>().settings();
                        let _ = commands::open_overlay(&app, &settings).await;
                    }
                });
            }
            "click-through" => {
                let enabled = !app.state::<AppState>().settings().click_through;
                let _ = commands::set_click_through(app.clone(), app.state(), enabled);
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
            show_main(tray.app_handle());
        }
    })
    .build(app)?;
    app.manage(TrayMenu { overlay, click_through, start, stop });
    sync(app);
    Ok(())
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Menu label for the overlay item.
pub fn overlay_menu_key(visible: bool) -> &'static str {
    if visible { "Tray.HideOverlay" } else { "Tray.Overlay" }
}

/// Refreshes labels and which of Start / Stop can be used. Safe before the tray exists.
pub fn sync(app: &AppHandle) {
    let Some(menu) = app.try_state::<TrayMenu>() else { return };
    let state = app.state::<AppState>();
    let settings = state.settings();
    let lang = settings.ui_language.as_str();
    let running = state.machine.is_busy();
    let overlay_open = app.get_webview_window(commands::OVERLAY).is_some_and(|w| w.is_visible().unwrap_or(true));
    let _ = menu.overlay.set_text(i18n::tray(lang, overlay_menu_key(overlay_open)));
    let _ = menu.click_through.set_text(i18n::tray(lang, "Tray.ClickThrough"));
    let _ = menu.click_through.set_checked(settings.click_through);
    let _ = menu.start.set_text(i18n::tray(lang, "Tray.Start"));
    let _ = menu.stop.set_text(i18n::tray(lang, "Tray.Stop"));
    let _ = menu.start.set_enabled(!running);
    let _ = menu.stop.set_enabled(running);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_menu_switches_with_visibility() {
        assert_eq!(overlay_menu_key(false), "Tray.Overlay");
        assert_eq!(overlay_menu_key(true), "Tray.HideOverlay");
    }
}
