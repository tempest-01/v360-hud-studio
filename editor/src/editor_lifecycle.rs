use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewWindowBuilder, Window};

pub const LABEL: &str = "main";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub path: String,
    pub text: String,
    pub view: View,
    pub selected: Option<String>,
    pub hit: Option<Hit>,
    pub safe_area: bool,
    pub caret: [u32; 2],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum View { Graph, Jsonc }

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Hit {
    pub path: String,
    pub route: Vec<String>,
    pub point: [u16; 2],
    pub layer: u32,
}

impl Draft {
    pub fn validate(&self) -> Result<(), String> {
        // Allow malformed/incomplete input and even an extra-large unsaved
        // buffer, but never silently truncate one to make parking work.
        if self.text.len() > 4 * crate::config::MAX_CONFIG_BYTES ||
            self.selected.as_ref().is_some_and(|path| path.len() > 8192) ||
            self.hit.as_ref().is_some_and(|hit| hit.path.len() > 8192 || hit.route.len() > 64 ||
                hit.route.iter().any(|part| part.len() > 8192) || hit.point.iter().any(|&n| n >= 480))
        {
            return Err("当前草稿或选择过大，未关闭编辑器。请先保存或缩小草稿。".into());
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Held {
    pub serial: u32,
    pub draft: Draft,
    pub dirty: bool,
}

#[derive(Debug, Default, Eq, PartialEq)]
enum Phase { #[default] Open, Parking, Parked, Opening }

#[derive(Debug, Eq, PartialEq)]
enum Action { None, Show, Open, AskQuit, Exit }

#[derive(Default)]
pub struct Lifecycle(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    phase: Phase,
    serial: u32,
    held: Option<Held>,
    ready: bool,
    want_open: bool,
    want_quit: bool,
    quitting: bool,
}

impl Inner {
    fn park(&mut self, draft: Draft, dirty: bool) -> Result<(), String> {
        if self.quitting || self.phase != Phase::Open || !self.ready || self.want_quit {
            return Err("编辑器正在切换状态；本次未关闭界面。".into());
        }
        self.serial = self.serial.wrapping_add(1);
        self.held = Some(Held { serial: self.serial, draft, dirty });
        self.phase = Phase::Parking;
        Ok(())
    }

    fn request(&mut self, quit: bool) -> Action {
        if self.quitting { return Action::None; }
        self.want_open |= !quit;
        self.want_quit |= quit;
        self.next()
    }

    fn next(&mut self) -> Action {
        if self.quitting { return Action::None; }
        match self.phase {
            Phase::Parking | Phase::Opening => Action::None,
            Phase::Parked if self.want_quit && !self.held.as_ref().is_some_and(|held| held.dirty) => {
                self.want_open = false;
                self.want_quit = false;
                self.quitting = true; // reserve native exit before another open request
                Action::Exit
            }
            Phase::Parked if self.want_open || self.want_quit => {
                self.want_open = false;
                self.phase = Phase::Opening;
                Action::Open
            }
            Phase::Open if self.want_quit && self.ready => {
                self.want_open = false;
                self.want_quit = false;
                Action::AskQuit
            }
            Phase::Open if self.want_open || self.want_quit => {
                self.want_open = false;
                Action::Show
            }
            _ => Action::None,
        }
    }

    fn destroyed(&mut self) -> Action {
        self.phase = Phase::Parked;
        self.ready = false;
        self.next()
    }

    fn opened(&mut self, ok: bool) -> Action {
        // Page IPC may arrive before its builder returns on the worker.
        // Do not overwrite the readiness it already registered in that case.
        if ok {
            self.phase = Phase::Open;
            self.next()
        } else {
            self.phase = Phase::Parked;
            self.want_open = false;
            self.want_quit = false;
            self.ready = false;
            Action::None
        }
    }

    fn ready(&mut self, serial: Option<u32>) -> Result<Action, String> {
        if !matches!(self.phase, Phase::Open | Phase::Opening) ||
            serial != self.held.as_ref().map(|held| held.serial)
        {
            return Err("草稿恢复状态已变化；未清除暂存内容。".into());
        }
        self.held = None;
        self.ready = true;
        Ok(self.next())
    }
}

impl Lifecycle {
    pub fn for_launch(background: bool) -> Self {
        Self(Mutex::new(Inner {
            phase: if background { Phase::Parked } else { Phase::Open },
            ..Inner::default()
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn held(&self) -> Option<Held> { self.lock().held.clone() }

    pub fn park(&self, draft: Draft, dirty: bool) -> Result<(), String> {
        self.lock().park(draft, dirty)
    }

    pub fn park_failed<R: Runtime>(&self, app: &AppHandle<R>) {
        let action = {
            let mut state = self.lock();
            if state.phase != Phase::Parking { return; }
            state.phase = Phase::Open;
            state.held = None; // existing page still owns its unmodified draft
            state.next()
        };
        dispatch(app, action);
    }

    pub fn ready<R: Runtime>(&self, app: &AppHandle<R>, serial: Option<u32>) -> Result<(), String> {
        let action = self.lock().ready(serial)?;
        dispatch(app, action);
        Ok(())
    }

    pub fn begin_quit(&self) -> bool {
        let mut state = self.lock();
        if state.quitting { return false; }
        state.quitting = true;
        true
    }

    pub fn quit_failed(&self) { self.lock().quitting = false; }

    pub fn frontend_can_park(&self) -> bool {
        let state = self.lock();
        state.phase == Phase::Open && state.ready && !state.quitting
    }

    pub fn can_ask_unresponsive_exit(&self) -> bool {
        let state = self.lock();
        state.phase == Phase::Open && state.ready && !state.quitting
    }
}

pub fn request_window_close<R: Runtime>(window: &Window<R>) -> bool {
    window.label() == LABEL && window.state::<Lifecycle>().frontend_can_park() &&
        window.app_handle().emit_to(LABEL, "editor-park-request", ()).is_ok()
}

pub fn request<R: Runtime>(app: &AppHandle<R>, quit: bool) {
    let action = app.state::<Lifecycle>().lock().request(quit);
    dispatch(app, action);
}

pub fn destroyed<R: Runtime>(app: &AppHandle<R>) {
    let action = app.state::<Lifecycle>().lock().destroyed();
    dispatch(app, action);
}

fn dispatch<R: Runtime>(app: &AppHandle<R>, action: Action) {
    match action {
        Action::None => {}
        Action::Show => crate::tray::reveal(app),
        Action::AskQuit => {
            crate::tray::reveal(app);
            crate::tray::ask_quit(app);
        }
        Action::Exit => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = crate::tray::finish_reserved_quit(&app) {
                    crate::tray::lifecycle_error(&app, &error);
                }
            });
        }
        Action::Open => {
            let app = app.clone();
            // Tauri documents a WebView2 deadlock if the window is built
            // synchronously in a Windows event handler. Use the worker.
            tauri::async_runtime::spawn_blocking(move || {
                let result = (|| {
                    let config = app.config().app.windows.iter().find(|item| item.label == LABEL)
                        .ok_or_else(|| "缺少主窗口配置".to_string())?;
                    WebviewWindowBuilder::from_config(&app, config)
                        .and_then(WebviewWindowBuilder::build)
                        .map_err(|e| e.to_string())
                })();
                let action = app.state::<Lifecycle>().lock().opened(result.is_ok());
                if let Err(error) = result {
                    crate::tray::lifecycle_error(&app, &format!("无法重新打开编辑器；后台任务和已暂存草稿仍保留。\n{error}"));
                } else {
                    crate::tray::reveal(&app);
                    dispatch(&app, action);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_login_creates_no_webview_until_activation() {
        let host = Lifecycle::for_launch(true);
        let mut s = host.lock();
        assert_eq!(s.next(), Action::None);
        assert_eq!(s.request(false), Action::Open);
        assert_eq!(s.request(false), Action::None);
        assert!(s.held.is_none());
        assert_eq!(Lifecycle::for_launch(true).lock().request(true), Action::Exit);
    }
    fn draft() -> Draft {
        Draft {
            path: "draft.jsonc".into(), text: "// 未保存\r\n{ invalid 🇨🇳".into(), view: View::Jsonc,
            selected: Some("$.nodes[0]".into()), hit: None, safe_area: true, caret: [3, 9],
        }
    }

    #[test]
    fn open_during_park_waits_for_destroy_and_recreates_once() {
        let mut state = Inner::default();
        state.ready(None).unwrap();
        state.park(draft(), true).unwrap();
        assert_eq!(state.request(false), Action::None);
        assert_eq!(state.destroyed(), Action::Open);
        assert_eq!(state.request(false), Action::None);
        assert_eq!(state.held.as_ref().unwrap().draft.text, draft().text);
        let serial = state.serial;
        assert!(state.ready(Some(serial + 1)).is_err());
        assert!(state.held.is_some());
        assert_eq!(state.ready(Some(serial)).unwrap(), Action::None);
        assert_eq!(state.opened(true), Action::Show);
        assert!(state.held.is_none());
    }

    #[test]
    fn dirty_tray_quit_waits_for_restore_and_failed_open_does_not_drop_draft() {
        let mut state = Inner::default();
        state.ready(None).unwrap();
        state.park(draft(), true).unwrap();
        assert_eq!(state.request(true), Action::None);
        assert_eq!(state.destroyed(), Action::Open);
        assert_eq!(state.opened(false), Action::None);
        assert_eq!(state.request(true), Action::Open);
        assert_eq!(state.opened(true), Action::Show);
        let serial = state.held.as_ref().unwrap().serial;
        assert_eq!(state.ready(Some(serial)).unwrap(), Action::AskQuit);
        assert_eq!(state.next(), Action::None);
    }

    #[test]
    fn clean_parked_tray_exit_needs_no_browser_and_quit_blocks_recreation() {
        let mut state = Inner::default();
        state.ready(None).unwrap();
        state.park(draft(), false).unwrap();
        assert_eq!(state.destroyed(), Action::None);
        assert_eq!(state.request(true), Action::Exit);
        assert!(state.quitting);
        assert_eq!(state.request(false), Action::None);
        assert!(state.park(draft(), false).is_err());
    }

    #[test]
    fn loading_frontend_cannot_park_or_acknowledge_a_foreign_snapshot() {
        let mut state = Inner::default();
        assert!(state.park(draft(), true).is_err());
        assert_eq!(state.request(true), Action::Show);
        assert!(state.ready(Some(9)).is_err());
        assert_eq!(state.ready(None).unwrap(), Action::AskQuit);
        let mut huge = draft();
        huge.text = "中".repeat(crate::config::MAX_CONFIG_BYTES * 2);
        assert!(huge.validate().is_err());
        assert!(draft().validate().is_ok());
    }
}
