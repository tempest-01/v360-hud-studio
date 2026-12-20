//! Best-effort, per-WebView hint. Do not suspend JS, change OS settings or trim
//! working sets. Scripts and subscriptions continue across a tray round trip.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{Manager, Runtime, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    ICoreWebView2_19,
};
use windows_core::Interface;

// Skip quick tray toggles. LOW can page cold data out; never select it just
// because the visible window lost focus or was briefly hidden.
const HIDDEN_GRACE: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Target(Mutex<State>);

#[derive(Default)]
struct State {
    hidden_since: Option<Instant>,
    worker_queued: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait(Duration),
    Apply,
    Stop,
}

impl Target {
    pub fn forget(&self) {
        // Invalidate the old WebView's delayed LOW request before destruction.
        self.show();
    }

    fn hide(&self, now: Instant) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.hidden_since.is_some() {
            return false;
        }
        state.hidden_since = Some(now);
        if state.worker_queued {
            return false;
        }
        state.worker_queued = true;
        true
    }

    fn show(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hidden_since
            .take()
            .is_some()
    }

    fn next(&self, now: Instant) -> Next {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.hidden_since {
            let left = HIDDEN_GRACE.saturating_sub(now.saturating_duration_since(since));
            if !left.is_zero() {
                return Next::Wait(left);
            }
            state.worker_queued = false;
            Next::Apply
        } else {
            state.worker_queued = false;
            Next::Stop
        }
    }

    fn is_low(&self, now: Instant) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hidden_since
            .is_some_and(|since| now.saturating_duration_since(since) >= HIDDEN_GRACE)
    }
}

pub fn request<R: Runtime>(window: &WebviewWindow<R>, hidden: bool) {
    let Some(target) = window.try_state::<Target>() else {
        return;
    };
    if hidden {
        if target.hide(Instant::now()) {
            let copy = window.clone();
            // Only one sleeping worker per WebView. Re-hiding before that
            // worker wakes reuses it with the new deadline; no thread buildup.
            if std::thread::Builder::new()
                .name("hud-hidden-memory".into())
                .spawn(move || {
                    loop {
                        let Some(target) = copy.try_state::<Target>() else {
                            return;
                        };
                        match target.next(Instant::now()) {
                            Next::Wait(left) => std::thread::sleep(left),
                            Next::Apply => {
                                apply_latest(&copy);
                                return;
                            }
                            Next::Stop => return,
                        }
                    }
                })
                .is_err()
            {
                target
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .worker_queued = false;
            }
        }
    } else if target.show() {
        // Restore NORMAL immediately as the tray request reveals the window.
        apply_latest(window);
    }
}

fn apply_latest<R: Runtime>(window: &WebviewWindow<R>) {
    let app = window.app_handle().clone();
    // WRY executes this closure on the WebView's UI thread. Read the current
    // state there so a delayed hide task cannot undo a more recent restore.
    let _ = window.with_webview(move |view| {
        let Some(target) = app.try_state::<Target>() else {
            return;
        };
        let mode = if target.is_low(Instant::now()) {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        // SAFETY: use the controller only within its UI-thread callback, and
        // query ICoreWebView2_19 rather than assuming the installed version.
        unsafe {
            if let Ok(core) = view.controller().CoreWebView2() {
                if let Ok(memory) = core.cast::<ICoreWebView2_19>() {
                    let _ = memory.SetMemoryUsageTargetLevel(mode);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_tray_round_trip_does_not_request_low() {
        let target = Target::default();
        let now = Instant::now();
        assert!(!target.is_low(now));
        assert!(!target.show());
        assert!(target.hide(now));
        assert!(!target.hide(now));
        assert_eq!(target.next(now), Next::Wait(HIDDEN_GRACE));
        assert!(target.show());
        assert!(!target.is_low(now + HIDDEN_GRACE));
        assert_eq!(target.next(now + HIDDEN_GRACE), Next::Stop);
    }

    #[test]
    fn rehiding_reuses_pending_worker_and_restore_invalidates_an_old_callback() {
        let target = Target::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(6);
        assert!(target.hide(now));
        assert!(target.show());
        assert!(!target.hide(later));
        assert_eq!(target.next(now + HIDDEN_GRACE), Next::Wait(later - now));
        assert_eq!(target.next(later + HIDDEN_GRACE), Next::Apply);
        assert!(target.is_low(later + HIDDEN_GRACE));
        assert!(target.show());
        assert!(!target.is_low(later + HIDDEN_GRACE));
    }
}
