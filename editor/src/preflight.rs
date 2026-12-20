//! Read-only PnP check. It never opens a USB/HID interface, claims it, or installs a driver.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
struct Counts {
    physical: u32,
    interfaces: u32,
    ready: u32,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub code: &'static str,
    pub message: &'static str,
    pub runtime: &'static str,
}

fn classify(c: Counts) -> Report {
    let (code, message) = match (c.physical, c.interfaces, c.ready) {
        (0, 0, 0) => (
            "absent",
            "Windows 未识别到 V360。检查屏幕 USB 数据连接后重试。",
        ),
        (n, _, _) if n > 1 => ("multiple", "Windows 识别到多台 V360。请只连接一台后重试。"),
        (1, 1, 1) => (
            "present",
            "Windows 已识别一台 V360，显示接口的 libusb0 驱动正常。DLL 加载、接口占用和写帧仍要启动后确认。",
        ),
        (1, 0..=1, 0) => (
            "interface",
            "已识别 V360，但未确认显示接口 MI_03 的 libusb0 驱动就绪。请先检查设备管理器。",
        ),
        _ => (
            "unknown",
            "设备或接口枚举不一致，无法确认连接。请在设备管理器检查后重试。",
        ),
    };
    Report { code, message, runtime: "unknown" }
}
fn unknown() -> Report {
    Report {
        code: "unknown",
        message: "未能读取 Windows 设备列表；连接状态未知。没有打开设备或更改驱动。",
        runtime: "unknown",
    }
}

#[cfg(windows)]
const SCRIPT: &str = r#"$ErrorActionPreference='Stop'
$items=@(Get-CimInstance -ClassName Win32_PnPEntity -Filter "PNPDeviceID LIKE 'USB%VID_345F&PID_9132%'" -OperationTimeoutSec 5)
if (@($items | Where-Object { $null -eq $_.Present }).Count -gt 0) { exit 2 }
$items=@($items | Where-Object { $_.Present -eq $true })
$p=@($items | Where-Object { $_.PNPDeviceID -match '^USB\\VID_345F&PID_9132\\' })
$i=@($items | Where-Object { $_.PNPDeviceID -match '^USB\\VID_345F&PID_9132&MI_03\\' })
$r=@($i | Where-Object { $_.Service -eq 'libusb0' -and $_.ConfigManagerErrorCode -eq 0 })
[Console]::Write((@{physical=$p.Count;interfaces=$i.Count;ready=$r.Count}|ConvertTo-Json -Compress))"#;

#[cfg(windows)]
pub fn inspect() -> Report {
    let pnp = inspect_script(SCRIPT);
    let runtime = match std::fs::metadata(crate::project_root::LIBUSB0_PATH) {
        Ok(meta) if meta.is_file() => "present",
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => "unknown",
        _ => "missing",
    };
    with_runtime(pnp, runtime)
}

#[cfg(windows)]
fn with_runtime(mut pnp: Report, runtime: &'static str) -> Report {
    pnp.runtime = runtime;
    if pnp.code == "present" {
        let (code, message) = match runtime {
            "missing" => ("runtime-missing", "已识别 V360 的显示接口，但缺少推屏用的 x64 libusb0.dll。编辑器可继续使用。"),
            "unknown" => ("unknown", "已识别 V360 的显示接口，但无法确认 libusb0.dll。未尝试打开设备。"),
            _ => (pnp.code, pnp.message),
        };
        pnp.code = code;
        pnp.message = message;
    }
    pnp
}

#[cfg(windows)]
fn inspect_script(script: &str) -> Report {
    use std::{
        io::Read,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    // Restrict the query to this VID/PID, count *present* composite parents, not
    // individual HID/audio children. Only aggregate counts leave the process.
    let Some(windows) = std::env::var_os("SystemRoot") else {
        return unknown();
    };
    let shell =
        std::path::PathBuf::from(windows).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let Ok(mut child) = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded,
        ])
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return unknown();
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return unknown(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(75)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return unknown();
            }
        }
    }
    let mut output = Vec::new();
    if child
        .stdout
        .take()
        .is_none_or(|out| out.take(512).read_to_end(&mut output).is_err())
    {
        return unknown();
    }
    serde_json::from_slice(&output)
        .map(classify)
        .unwrap_or_else(|_| unknown())
}
#[cfg(not(windows))]
pub fn inspect() -> Report {
    unknown()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn windows_script_handles_fixture_without_touching_hardware() {
        // Replace the inventory source, not the classifier. No CIM call can run.
        let fake=SCRIPT.replace("Get-CimInstance -ClassName Win32_PnPEntity -Filter \"PNPDeviceID LIKE 'USB%VID_345F&PID_9132%'\" -OperationTimeoutSec 5",
            "[pscustomobject]@{Present=$true;PNPDeviceID='USB\\VID_345F&PID_9132\\TEST'};[pscustomobject]@{Present=$true;PNPDeviceID='USB\\VID_345F&PID_9132&MI_03\\TEST';Service='libusb0';ConfigManagerErrorCode=0}");
        assert!(!fake.contains("Get-CimInstance"));
        assert_eq!(inspect_script(&fake).code, "present");
    }
    #[cfg(windows)]
    #[test]
    fn device_and_dll_evidence_are_distinct() {
        let ready = || classify(Counts { physical: 1, interfaces: 1, ready: 1 });
        let absent = || classify(Counts { physical: 0, interfaces: 0, ready: 0 });
        assert_eq!(with_runtime(ready(), "missing").code, "runtime-missing");
        assert_eq!(with_runtime(ready(), "unknown").code, "unknown");
        assert_eq!(with_runtime(ready(), "present").code, "present");
        let no_device = with_runtime(absent(), "missing");
        assert_eq!((no_device.code, no_device.runtime), ("absent", "missing"));
    }

    #[test]
    fn no_usb_open_for_absent_busy_or_ambiguous_inventory() {
        for ((physical, interfaces, ready), result) in [
            ((0, 0, 0), "absent"),
            ((1, 0, 0), "interface"),
            ((1, 1, 0), "interface"),
            ((1, 1, 1), "present"),
            ((2, 2, 2), "multiple"),
            ((0, 1, 1), "unknown"),
        ] {
            assert_eq!(
                classify(Counts {
                    physical,
                    interfaces,
                    ready
                })
                .code,
                result
            );
        }
        assert_eq!(unknown().code, "unknown");
    }
}
