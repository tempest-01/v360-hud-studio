//! Read-only PawnIO driver registration/state; no writes, driver controls or elevation here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[cfg(not(all(windows, feature = "sensor-review")))]
    Unavailable,
    #[cfg(all(windows, feature = "sensor-review"))]
    NotInstalled,
    #[cfg(all(windows, feature = "sensor-review"))]
    Running,
    #[cfg(all(windows, feature = "sensor-review"))]
    NotRunning,
    #[cfg(all(windows, feature = "sensor-review"))]
    Unknown,
}

#[cfg(all(windows, feature = "sensor-review"))]
use windows_sys::Win32::{
    Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
    System::Services::{CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
        SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS, SERVICE_STOPPED,
        SERVICE_PAUSED},
};

#[cfg(all(windows, feature = "sensor-review"))]
fn from_status(result: Result<u32, u32>, open_service: bool) -> Status {
    match result {
        Ok(SERVICE_RUNNING) => Status::Running,
        Ok(SERVICE_STOPPED | SERVICE_PAUSED) => Status::NotRunning,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) if open_service => Status::NotInstalled,
        // Disabled permissions, service start/stop in progress or unexpected API errors.
        _ => Status::Unknown,
    }
}

#[cfg(all(windows, feature = "sensor-review"))]
pub fn inspect() -> Status {
    use std::ptr::null;
    struct Owned(SC_HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) { unsafe { CloseServiceHandle(self.0); } }
    }
    // Query the local SCM only. No start/stop/control rights, network or service enumeration.
    let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    if scm.is_null() { return Status::Unknown; }
    let scm = Owned(scm);
    let name: Vec<u16> = "PawnIO\0".encode_utf16().collect();
    let service = unsafe { OpenServiceW(scm.0, name.as_ptr(), SERVICE_QUERY_STATUS) };
    if service.is_null() { return from_status(Err(unsafe { GetLastError() }), true); }
    let service = Owned(service);
    let mut result = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(service.0, &mut result) } == 0 {
        return from_status(Err(unsafe { GetLastError() }), false);
    }
    from_status(Ok(result.dwCurrentState), false)
}

pub fn open_site() -> Result<(), String> {
    #[cfg(all(windows, feature = "sensor-review"))]
    return crate::desktop_support::OfficialSite::PawnIo.open();
    #[cfg(not(all(windows, feature = "sensor-review")))]
    Err("此档不提供 PawnIO 安装入口".into())
}

#[cfg(all(test, windows, feature = "sensor-review"))]
mod tests {
    use super::*;
    use windows_sys::Win32::{Foundation::ERROR_ACCESS_DENIED, System::Services::SERVICE_START_PENDING};

    #[test]
    fn distinguishes_absent_stopped_running_pending_and_unreadable() {
        assert_eq!(from_status(Ok(SERVICE_RUNNING), false), Status::Running);
        assert_eq!(from_status(Ok(SERVICE_STOPPED), false), Status::NotRunning);
        assert_eq!(from_status(Ok(SERVICE_PAUSED), false), Status::NotRunning);
        assert_eq!(from_status(Err(ERROR_SERVICE_DOES_NOT_EXIST), true), Status::NotInstalled);
        assert_eq!(from_status(Err(ERROR_SERVICE_DOES_NOT_EXIST), false), Status::Unknown);
        assert_eq!(from_status(Err(ERROR_ACCESS_DENIED), true), Status::Unknown);
        assert_eq!(from_status(Ok(SERVICE_START_PENDING), false), Status::Unknown);
    }
}

#[cfg(all(test, not(feature = "sensor-review")))]
#[test]
fn core_has_no_pawnio_open_action() { assert!(open_site().is_err()); }
