//! HID feature-report transport for the display controller.
//!
//! The controller exposes its control plane on HID interface 0. Every message
//! is an 8-byte feature report; the transport prefixes a zero report ID
//! because the device has no numbered reports.

use std::ffi::CStr;

use hidapi::{DeviceInfo, HidApi, HidDevice};

use crate::hid_reports::{
    Command, COMMIT_COMMAND, INIT_SEQUENCE, POST_FRAME_SEQUENCE,
};

pub const VID: u16 = 0x345F;
pub const PID: u16 = 0x9132;
const HID_INTERFACE: i32 = 0;

/// Locate the single HID control interface of the display.
pub fn find_hid_interface() -> Result<Vec<DeviceInfo>, String> {
    let api = HidApi::new().map_err(|e| format!("HidApi::new failed: {e}"))?;
    let entries: Vec<DeviceInfo> = api.device_list().cloned().collect();

    let candidates: Vec<&DeviceInfo> = entries
        .iter()
        .filter(|e| e.vendor_id() == VID && e.product_id() == PID)
        .collect();
    if candidates.is_empty() {
        return Err(format!(
            "no HID interface found for {VID:04X}:{PID:04X}; the screen may be unplugged"
        ));
    }

    let mut matches: Vec<DeviceInfo> = candidates
        .iter()
        .filter(|e| e.interface_number() == HID_INTERFACE)
        .filter(|e| matches!(e.usage_page(), 0x00 | 0xFF00))
        .map(|e| (*e).clone())
        .collect();
    if matches.is_empty() {
        matches = candidates
            .iter()
            .filter(|e| e.interface_number() == HID_INTERFACE)
            .map(|e| (*e).clone())
            .collect();
    }
    if matches.len() != 1 {
        return Err(format!(
            "expected exactly one HID control interface, found {}",
            matches.len()
        ));
    }
    Ok(matches)
}

/// Open the HID control interface.
pub struct FeatureChannel {
    device: HidDevice,
}

impl FeatureChannel {
    pub fn open() -> Result<Self, String> {
        let interface = find_hid_interface()?
            .into_iter()
            .next()
            .ok_or_else(|| "no HID control interface".to_string())?;
        let api = HidApi::new().map_err(|e| format!("HidApi::new failed: {e}"))?;
        let device = api
            .open_path(interface.path())
            .map_err(|e| format!("failed to open HID control interface: {e}"))?;
        Ok(Self { device })
    }

    /// Write one 8-byte feature report. The device expects a leading zero
    /// report ID, so nine bytes go out.
    pub fn set_feature(&self, report: &[u8; 8]) -> Result<(), String> {
        let mut packet = [0u8; 9];
        packet[1..].copy_from_slice(report);
        self.device
            .send_feature_report(&packet)
            .map_err(|e| format!("HID feature write failed: {e}"))?;
        Ok(())
    }

    /// Read back the current 8-byte feature report.
    pub fn get_feature(&self) -> Result<[u8; 8], String> {
        let mut buf = [0u8; 9];
        let len = self
            .device
            .get_feature_report(&mut buf)
            .map_err(|e| format!("HID feature read failed: {e}"))?;
        if len == 9 && buf[0] == 0 {
            let mut out = [0u8; 8];
            out.copy_from_slice(&buf[1..9]);
            Ok(out)
        } else if len == 8 {
            let mut out = [0u8; 8];
            out.copy_from_slice(&buf[0..8]);
            Ok(out)
        } else {
            Err(format!("unexpected HID feature read length: {len}"))
        }
    }

    /// Send one command and, when the controller must answer, read the reply.
    ///
    /// A failed read is not fatal: the official sequence tolerates it and the
    /// panel still comes up.
    pub fn issue(&self, command: &Command) -> Result<(), String> {
        self.set_feature(&command.report)?;
        if command.need_read {
            let _ = self.get_feature();
        }
        Ok(())
    }
}

/// Replay the 76-command cold-start sequence.
///
/// The sequence has no millisecond delays; the read-back handshake is what
/// paces the controller.
pub fn initialize_display(channel: &FeatureChannel) -> Result<usize, String> {
    let mut sent = 0usize;
    for command in INIT_SEQUENCE {
        channel.issue(command)?;
        sent += 1;
    }
    Ok(sent)
}

/// Send the commands that release mem-freeze once the first frame arrived.
pub fn enable_after_first_frame(channel: &FeatureChannel) -> Result<usize, String> {
    let mut sent = 0usize;
    for command in POST_FRAME_SEQUENCE {
        channel.issue(command)?;
        sent += 1;
    }
    Ok(sent)
}

/// Send the keep-alive command that keeps the controller awake.
pub fn commit(channel: &FeatureChannel) -> Result<(), String> {
    channel.issue(&COMMIT_COMMAND)
}

/// Human readable description of a command, for logs.
pub fn describe(command: &Command) -> String {
    let hex: Vec<String> = command.report.iter().map(|b| format!("{b:02x}")).collect();
    format!("{} (read={})", hex.join(" "), command.need_read)
}

/// Keep the CStr import meaningful for path handling in callers.
pub fn path_of(info: &DeviceInfo) -> &CStr {
    info.path()
}
