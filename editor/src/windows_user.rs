//! Windows self-token reads and a system-wide (per user) editor lifetime guard.
//! A same-user Windows event can only ask the owner to reveal its editor.
use std::{io, mem::{size_of, size_of_val}, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, SetLastError, WAIT_OBJECT_0},
    Security::{
        Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1},
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    System::Threading::{CreateEventExW, CreateMutexExW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE,
        OpenEventW, OpenProcessToken, SetEvent, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject},
};

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) { unsafe { CloseHandle(self.0); } }
}

struct LocalMemory(*mut std::ffi::c_void);
impl Drop for LocalMemory {
    fn drop(&mut self) { unsafe { LocalFree(self.0); } }
}

fn token() -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(handle))
}

#[cfg(feature = "sensor-review")]
pub fn elevated() -> io::Result<bool> {
    use windows_sys::Win32::Security::{TOKEN_ELEVATION, TokenElevation};
    let token = token()?;
    let mut resolved = 0;
    let mut value = TOKEN_ELEVATION::default();
    if unsafe { GetTokenInformation(token.0, TokenElevation, (&mut value as *mut TOKEN_ELEVATION).cast(),
        size_of::<TOKEN_ELEVATION>() as u32, &mut resolved) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(value.TokenIsElevated != 0)
}

fn user_sid() -> io::Result<String> {
    let token = token()?;
    let mut amount = 0u32;
    // A u64-aligned buffer is needed for TOKEN_USER's native pointer.
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut amount); }
    if !(size_of::<TOKEN_USER>()..=4096).contains(&(amount as usize)) {
        return Err(io::Error::other("Windows 未提供有效用户标识"));
    }
    let mut data = vec![0usize; (amount as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetTokenInformation(token.0, TokenUser, data.as_mut_ptr().cast(),
        size_of_val(data.as_slice()) as u32, &mut amount) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe { &*data.as_ptr().cast::<TOKEN_USER>() };
    let mut utf16 = null_mut();
    if unsafe { ConvertSidToStringSidW(result.User.Sid, &mut utf16) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = LocalMemory(utf16.cast());
    // ConvertSidToStringSidW provides a NUL-terminated canonical string.
    let size = (0..256).find(|&i| unsafe { *utf16.add(i) == 0 })
        .ok_or_else(|| io::Error::other("Windows 用户标识过长"))?;
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(utf16, size) });
    if !sid.starts_with("S-1-") || !sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return Err(io::Error::other("Windows 未返回规范的用户标识"));
    }
    Ok(sid)
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

pub struct Instance { _held: OwnedHandle }
impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> { Self::with_name("Local.Valkyrie.HUD.Editor.Singleton.v1") }

    fn with_name(product: &str) -> io::Result<Option<Self>> {
        let sid = user_sid()?;
        // The same Windows account uses the same SID across elevation / directories / profiles.
        // Global is for cross-session visibility; the SID scopes it to the account.
        let name = wide(&format!("Global\\{product}.{sid}"));
        let sd = wide(&format!("D:P(A;;0x00100000;;;{sid})(A;;GA;;;SY)"));
        let mut descriptor = null_mut();
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sd.as_ptr(), SDDL_REVISION_1,
            &mut descriptor, null_mut()) } == 0
        { return Err(io::Error::last_os_error()); }
        let _guard = LocalMemory(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // Request SYNCHRONIZE only. No ownership, wait/release, state modification or inherited handles.
        // This avoids requesting write to a mutex created by an elevated same-account process.
        let h = unsafe {
            SetLastError(0);
            CreateMutexExW(&attributes, name.as_ptr(), 0, SYNCHRONIZATION_SYNCHRONIZE)
        };
        let code = unsafe { GetLastError() };
        if h.is_null() { return Err(io::Error::from_raw_os_error(code as i32)); }
        let h = OwnedHandle(h);
        if code == ERROR_ALREADY_EXISTS { return Ok(None); }
        Ok(Some(Self { _held: h }))
    }
}

const ACTIVATE_EVENT: &str = "Valkyrie.HUD.Editor.Activate.v1";

fn activation_name(product: &str, sid: &str) -> Vec<u16> {
    // The existing mutex stays global per account. A notification does not
    // move a window across Windows desktop sessions.
    wide(&format!("Local\\{product}.{sid}"))
}

fn create_activation_event(product: &str) -> io::Result<OwnedHandle> {
    let sid = user_sid()?;
    let name = activation_name(product, &sid);
    // Same-account SYNCHRONIZE and EVENT_MODIFY_STATE only; never reduce the
    // normal integrity policy (mixed elevation can still use the tray).
    let sd = wide(&format!("D:P(A;;0x00100002;;;{sid})(A;;GA;;;SY)"));
    let mut descriptor = null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sd.as_ptr(), SDDL_REVISION_1,
        &mut descriptor, null_mut()) } == 0 { return Err(io::Error::last_os_error()); }
    let _descriptor = LocalMemory(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    unsafe {
        // Auto-reset and initially unsignalled: repeated launches coalesce.
        SetLastError(0);
        let handle = CreateEventExW(&attributes, name.as_ptr(), 0, SYNCHRONIZATION_SYNCHRONIZE);
        let code = GetLastError();
        if handle.is_null() { return Err(io::Error::from_raw_os_error(code as i32)); }
        let owned = OwnedHandle(handle);
        // An unexpected pre-existing object is not an authorized owner.
        if code == ERROR_ALREADY_EXISTS { return Err(io::Error::from_raw_os_error(code as i32)); }
        Ok(owned)
    }
}

fn signal_activation(product: &str) -> io::Result<()> {
    let name = activation_name(product, &user_sid()?);
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if handle.is_null() { return Err(io::Error::last_os_error()); }
    let handle = OwnedHandle(handle);
    if unsafe { SetEvent(handle.0) } == 0 { return Err(io::Error::last_os_error()); }
    Ok(())
}

pub fn activate_editor() -> bool {
    for attempt in 0..4 {
        match signal_activation(ACTIVATE_EVENT) {
            Ok(()) => return true,
            Err(error) if error.kind() == io::ErrorKind::NotFound && attempt < 3 =>
                std::thread::sleep(std::time::Duration::from_millis(60)),
            Err(_) => return false,
        }
    }
    false
}

pub fn listen_for_editor_activation(wake: impl Fn() + Send + 'static) {
    // The thread creates and owns its HANDLE. It never opens or changes
    // another process and receives no data, command string or path.
    let _ = std::thread::Builder::new().name("hud-editor-activation".into()).spawn(move || {
        let Ok(event) = create_activation_event(ACTIVATE_EVENT) else { return; };
        while unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
            wake();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader}, os::windows::process::CommandExt,
              process::{Child, Command, Stdio}, time::{SystemTime, UNIX_EPOCH}};

    #[test]
    #[ignore = "only spawned by the synchronization test"]
    fn instance_fixture_child() {
        let Ok(name) = std::env::var("VALKYRIE_FIXTURE_INSTANCE") else { return; };
        assert!(name.starts_with("Valkyrie.Test.0a3b1de7."));
        assert!(name["Valkyrie.Test.0a3b1de7.".len()..].bytes().all(|b| b.is_ascii_digit() || b == b'.'));
        let guard = Instance::with_name(&name).unwrap();
        if guard.is_some() {
            println!("FIXTURE-INSTANCE-HELD");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            drop(guard);
        } else {
            println!("FIXTURE-INSTANCE-BUSY");
        }
    }

    #[test]
    fn same_user_notification_is_auto_reset_and_cannot_replace_owner() {
        let fixture = format!("Valkyrie.Test.Activation.{}.{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
        assert!(signal_activation(&fixture).is_err());
        let event = create_activation_event(&fixture).unwrap();
        assert!(create_activation_event(&fixture).is_err());
        assert_ne!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_OBJECT_0);
        signal_activation(&fixture).unwrap();
        signal_activation(&fixture).unwrap();
        assert_eq!(unsafe { WaitForSingleObject(event.0, 1000) }, WAIT_OBJECT_0);
        assert_ne!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_OBJECT_0);
        drop(event);
        assert!(signal_activation(&fixture).is_err());
    }

    #[test]
    fn simultaneous_windows_children_admit_only_one_and_reopen_on_exit() {
        let name = format!("Valkyrie.Test.0a3b1de7.{}.{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
        let spawn = || Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "windows_user::tests::instance_fixture_child", "--ignored", "--nocapture"])
            .env("VALKYRIE_FIXTURE_INSTANCE", &name).stdin(Stdio::piped()).stdout(Stdio::piped())
            .creation_flags(0x0800_0000).spawn().unwrap();
        let mut a = spawn();
        let mut b = spawn();
        let held = |child: &mut Child| {
            let mut output = BufReader::new(child.stdout.as_mut().unwrap());
            let mut line = String::new();
            loop {
                assert_ne!(output.read_line(&mut line).unwrap(), 0, "fixture reported no decision");
                if line.trim().ends_with("FIXTURE-INSTANCE-HELD") { return true; }
                if line.trim().ends_with("FIXTURE-INSTANCE-BUSY") { return false; }
                line.clear();
            }
        };
        let state = (held(&mut a), held(&mut b));
        drop(a.stdin.take());
        drop(b.stdin.take());
        assert!(a.wait().unwrap().success());
        assert!(b.wait().unwrap().success());
        assert_ne!(state.0, state.1, "exactly one child can run before either exits");
        assert!(Instance::with_name(&name).unwrap().is_some(), "a stopped owner leaves no stale lock");
    }
}
