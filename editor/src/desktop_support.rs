use std::io::ErrorKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Runtime { Ready, Missing, Unknown }

#[derive(Clone, Copy)]
pub enum OfficialSite { WebView2, LibUsb, FFmpeg, #[cfg(feature = "sensor-review")] PawnIo }

impl OfficialSite {
    pub fn url(self) -> &'static str {
        match self {
            Self::WebView2 => "https://developer.microsoft.com/en-us/microsoft-edge/webview2/",
            Self::FFmpeg => "https://ffmpeg.org/download.html#build-windows",
            Self::LibUsb => "https://sourceforge.net/projects/libusb-win32/files/libusb-win32-releases/1.2.2.0/",
            #[cfg(feature = "sensor-review")]
            Self::PawnIo => "https://pawnio.eu/",
        }
    }

    pub fn open(self) -> Result<(), String> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        // A fixed trusted URL. No installer, command, arguments or caller-supplied URL.
        let target: Vec<u16> = self.url().encode_utf16().chain([0]).collect();
        let result = unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), 1) };
        if (result as isize) > 32 { Ok(()) } else {
            Err(format!("无法打开默认浏览器，请手动访问 {}", self.url()))
        }
    }
}

fn interpret(pv: std::io::Result<String>) -> Runtime {
    match pv {
        Ok(value) if value.is_empty() || value == "0.0.0.0" => Runtime::Missing,
        Ok(value) => {
            let fields = value.split('.').collect::<Vec<_>>();
            if fields.len() == 4 && fields.iter().all(|f| !f.is_empty() &&
                f.bytes().all(|b| b.is_ascii_digit()) && f.parse::<u32>().is_ok()) {
                if fields.iter().any(|f| f.parse::<u32>().unwrap_or(0) != 0) { Runtime::Ready } else { Runtime::Missing }
            } else { Runtime::Unknown }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Runtime::Missing,
        Err(_) => Runtime::Unknown,
    }
}

fn combine(machine: Runtime, user: Runtime) -> Runtime {
    if machine == Runtime::Ready || user == Runtime::Ready { Runtime::Ready }
    else if machine == Runtime::Missing && user == Runtime::Missing { Runtime::Missing }
    else { Runtime::Unknown }
}

/// Official Microsoft Evergreen detection method. Unlike querying the Loader
/// version, this does not mistake an Edge Beta/Dev/Canary install for Evergreen.
/// Reads only pv on the two documented keys; never launches WebView/Edge.
pub fn webview_status() -> Runtime {
    use winreg::{RegKey, enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_32KEY}};
    const KEY: &str = r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(KEY, KEY_QUERY_VALUE | KEY_WOW64_32KEY)
        .and_then(|k| k.get_value::<String, _>("pv"));
    let user = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(KEY, KEY_QUERY_VALUE)
        .and_then(|k| k.get_value::<String, _>("pv"));
    combine(interpret(machine), interpret(user))
}

pub fn offer_webview_help(runtime_confirmed_missing: bool) {
    let explanation = if runtime_confirmed_missing {
        "未检测到 Microsoft Edge WebView2 Evergreen Runtime。它是打开编辑器所必需的，程序不会替你下载、安装或提权。"
    } else {
        "无法打开编辑器。请先确认 Microsoft Edge WebView2 Evergreen Runtime 已安装并可用。程序不会替你下载、安装或提权。"
    };
    if rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error)
        .set_title("V360 HUD Studio · 编辑器启动检查")
        .set_description(format!("{explanation}\n\n是否打开微软官方页面？请选择 x64 的 Evergreen 运行时。"))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show() == rfd::MessageDialogResult::Yes
    {
        if let Err(message) = OfficialSite::WebView2.open() {
            rfd::MessageDialog::new().set_title("Microsoft WebView2").set_description(message).show();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_missing_registered_and_unreadable_runtime() {
        let missing = interpret(Err(std::io::Error::from(ErrorKind::NotFound)));
        let denied = interpret(Err(std::io::Error::from(ErrorKind::PermissionDenied)));
        let installed = interpret(Ok("144.0.3682.38".into()));
        assert_eq!(combine(missing, missing), Runtime::Missing);
        assert_eq!(combine(denied, missing), Runtime::Unknown);
        assert_eq!(combine(denied, installed), Runtime::Ready);
        assert_eq!(interpret(Ok("0.0.0.0".into())), Runtime::Missing);
        assert_eq!(interpret(Ok("nodev".into())), Runtime::Unknown);
        assert_eq!(interpret(Ok("1.2.3.4 beta".into())), Runtime::Unknown);
        assert_eq!(interpret(Ok("+1.2.3.4".into())), Runtime::Unknown);
    }
}
