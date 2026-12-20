use tauri::{AppHandle, Emitter, Manager, Runtime, Window, WindowEvent};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::{StreamControl, editor_lifecycle::{self, Lifecycle}};

pub fn install<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "tray.open", "打开编辑器", true, None::<&str>)?;
    let start = MenuItem::with_id(app, "tray.start", "启动推流", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "tray.stop", "停止推流", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray.quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &start, &stop, &quit])?;
    TrayIconBuilder::with_id("valkyrie-hud-tray")
        .menu(&menu)
        .icon(tauri::include_image!("icons/tray.png"))
        .show_menu_on_left_click(false)
        .tooltip("V360 HUD Studio")
        .on_tray_icon_event(|tray, event| {
            if matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) {
                editor_lifecycle::request(tray.app_handle(), false);
            }
        })
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray.open" => editor_lifecycle::request(app, false),
            "tray.start" => {
                if let Some(control) = app.try_state::<StreamControl>() {
                    match control.0.start() {
                        Ok(()) => report_action(app, "已从托盘请求启动推流，结果见推屏状态"),
                        Err(error) => report_action_error(app, &error),
                    }
                }
            }
            "tray.stop" => {
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Some(control) = app.try_state::<StreamControl>() {
                        match control.0.stop() {
                            Ok(()) => report_action(&app, "已从托盘请求停止推流，结果见推屏状态"),
                            Err(error) => report_action_error(&app, &error),
                        }
                    }
                });
            }
            "tray.quit" => editor_lifecycle::request(app, true),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// A loaded editor acknowledges immediately; its draft dialog can then
/// stay open indefinitely. If it hangs, do not silently discard a draft.
pub fn ask_quit<R: Runtime>(app: &AppHandle<R>) {
    let Some(guard) = app.try_state::<crate::TrayQuitState>() else { return };
    let token = guard.arm();
    if app.emit_to("main", "tray-quit-request", ()).is_err() {
        guard.ack();
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let still_waiting = app
            .try_state::<crate::TrayQuitState>()
            .is_some_and(|state| state.is_current(token));
        if !still_waiting || !app.state::<Lifecycle>().can_ask_unresponsive_exit() { return; }
        if rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title("V360 HUD Studio 未响应")
            .set_description("退出会停止推屏和采样。未保存的草稿可能丢失。仍要退出吗？")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show() == rfd::MessageDialogResult::Yes
            && app.state::<crate::TrayQuitState>().is_current(token)
            && app.state::<Lifecycle>().can_ask_unresponsive_exit()
        {
            if let Err(error) = quit_when_stream_stops(&app) {
                report_action_error(&app, &error);
            }
        }
    });
}

pub fn quit_when_stream_stops<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let lifecycle = app.state::<Lifecycle>();
    if !lifecycle.begin_quit() { return Err("应用正在退出，请稍后再试".into()); }
    finish_reserved_quit(app)
}

pub fn finish_reserved_quit<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let lifecycle = app.state::<Lifecycle>();
    let result = (|| {
        if let Some(control) = app.try_state::<StreamControl>() {
            control.0.sensor.shutdown()?;
            control.0.prepare_to_quit()?;
        }
        Ok(())
    })();
    if result.is_err() { lifecycle.quit_failed(); } else { app.exit(0); }
    result
}

fn report_action<R: Runtime>(app: &AppHandle<R>, message: &str) {
    let _ = app.emit_to("main", "tray-action", message.to_owned());
}

fn report_action_error<R: Runtime>(app: &AppHandle<R>, error: &str) {
    let _ = app.emit_to("main", "tray-action-error", error.to_owned());
}

pub fn reveal<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        #[cfg(windows)]
        crate::webview_memory::request(&window, false);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn lifecycle_error<R: Runtime>(app: &AppHandle<R>, error: &str) {
    if app.get_webview_window("main").is_some() {
        report_action_error(app, error);
    } else {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("V360 HUD Studio")
            .set_description(error)
            .show();
    }
}

/// Safe fallback for a still-loading WebView, IME, invalid inspector input,
/// or an oversized draft that cannot be transferred intact.
pub fn hide_preserving_input<R: Runtime>(app: &AppHandle<R>) {
    if let Some(control) = app.try_state::<StreamControl>() { control.0.sensor.diagnostic(false); }
    if let Some(window) = app.get_webview_window(editor_lifecycle::LABEL) {
        let _ = window.hide();
        #[cfg(windows)]
        if matches!(window.is_visible(), Ok(false)) { crate::webview_memory::request(&window, true); }
    }
}

pub fn handle_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        #[cfg(windows)]
        if editor_lifecycle::request_window_close(window) {
            return; // Snapshot the live document in the same path as the explicit button.
        }
        hide_preserving_input(window.app_handle());
    }
}
