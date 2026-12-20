//! Device and endpoint validation.
//!
//! The checks live here so they can be exercised with test doubles instead
//! of requiring the real screen to be attached.

use crate::libusb0::{
    is_out, transfer_type, ConfigDescriptor, DeviceDescriptor, EndpointDescriptor,
    InterfaceDescriptor, UsbDevice, UsbDeviceHandle, TRANSFER_TYPE_BULK,
};

pub const TARGET_VID: u16 = 0x345F;
pub const TARGET_PID: u16 = 0x9132;
pub const DISPLAY_INTERFACE: u8 = 3;
pub const DISPLAY_ENDPOINT: u8 = 0x04;
pub const VENDOR_CLASS: u8 = 0xFF;

/// A device that matched the target vendor and product id.
#[derive(Debug, Clone, Copy)]
pub struct Match {
    pub bus: u32,
    pub address: u8,
}

/// Pick the single device with the target ids.
pub fn select_target(
    devices: &[*mut UsbDevice],
    descriptor_of: impl Fn(*mut UsbDevice) -> DeviceDescriptor,
) -> Result<Match, String> {
    let matches: Vec<&*mut UsbDevice> = devices
        .iter()
        .filter(|d| {
            let desc = descriptor_of(**d);
            desc.idVendor == TARGET_VID && desc.idProduct == TARGET_PID
        })
        .collect();
    if matches.is_empty() {
        return Err(format!(
            "no {TARGET_VID:04X}:{TARGET_PID:04X} device found"
        ));
    }
    if matches.len() > 1 {
        return Err(format!(
            "expected exactly one {TARGET_VID:04X}:{TARGET_PID:04X} device, found {}",
            matches.len()
        ));
    }
    Ok(Match {
        bus: 0,
        address: 0,
    })
}

/// Find the vendor-specific display interface.
pub fn select_display_interface(
    interfaces: &[InterfaceDescriptor],
) -> Result<InterfaceDescriptor, String> {
    interfaces
        .iter()
        .find(|i| i.bInterfaceNumber == DISPLAY_INTERFACE)
        .copied()
        .ok_or_else(|| format!("interface {DISPLAY_INTERFACE} not present"))
}

/// The interface must be vendor specific.
pub fn check_interface_class(interface: &InterfaceDescriptor) -> Result<(), String> {
    if interface.bInterfaceClass != VENDOR_CLASS {
        return Err(format!(
            "interface {DISPLAY_INTERFACE} class is 0x{:02X}, expected 0x{VENDOR_CLASS:02X}",
            interface.bInterfaceClass
        ));
    }
    Ok(())
}

/// The pixel stream must leave through a bulk OUT endpoint.
pub fn check_display_endpoint(endpoints: &[EndpointDescriptor]) -> Result<EndpointDescriptor, String> {
    // Match the endpoint number first: an IN endpoint with the same number
    // must be reported as a direction problem, not as a missing endpoint.
    let endpoint = endpoints
        .iter()
        .find(|e| e.bEndpointAddress & 0x7F == DISPLAY_ENDPOINT)
        .copied()
        .ok_or_else(|| format!("endpoint 0x{DISPLAY_ENDPOINT:02X} not present"))?;
    if !is_out(endpoint.bEndpointAddress) {
        return Err(format!(
            "endpoint 0x{:02X} is not an OUT endpoint",
            endpoint.bEndpointAddress
        ));
    }
    if transfer_type(endpoint.bmAttributes) != TRANSFER_TYPE_BULK {
        return Err(format!(
            "endpoint 0x{:02X} transfer type is {}, expected bulk(2)",
            endpoint.bEndpointAddress,
            transfer_type(endpoint.bmAttributes)
        ));
    }
    Ok(endpoint)
}

/// The configuration descriptor must exist.
pub fn check_config(config: &ConfigDescriptor) -> Result<(), String> {
    if config.bNumInterfaces == 0 {
        return Err("configuration exposes no interfaces".to_string());
    }
    Ok(())
}

/// Write a frame in chunks, rejecting anything that is not a whole frame.
pub fn write_frame_chunks(
    write: &mut dyn FnMut(&[u8]) -> Result<usize, String>,
    frame: &[u8],
    chunk: usize,
) -> Result<usize, String> {
    if chunk == 0 {
        return Err("chunk size must not be zero".to_string());
    }
    let mut total = 0usize;
    for part in frame.chunks(chunk) {
        let written = write(part)?;
        if written != part.len() {
            return Err(format!("short USB write: {written}/{} bytes", part.len()));
        }
        total += written;
    }
    if total != frame.len() {
        return Err(format!(
            "frame incomplete: {total}/{} bytes",
            frame.len()
        ));
    }
    Ok(total)
}

/// Placeholder handle type alias so callers do not depend on the FFI module.
pub type Handle = UsbDeviceHandle;

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(number: u8, class: u8) -> InterfaceDescriptor {
        InterfaceDescriptor {
            bLength: 9,
            bDescriptorType: 4,
            bInterfaceNumber: number,
            bAlternateSetting: 0,
            bNumEndpoints: 1,
            bInterfaceClass: class,
            bInterfaceSubClass: 0,
            bInterfaceProtocol: 0,
            iInterface: 0,
            endpoint: std::ptr::null_mut(),
            extra: std::ptr::null_mut(),
            extralen: 0,
        }
    }

    fn endpoint(address: u8, attributes: u8) -> EndpointDescriptor {
        EndpointDescriptor {
            bLength: 7,
            bDescriptorType: 5,
            bEndpointAddress: address,
            bmAttributes: attributes,
            wMaxPacketSize: 512,
            bInterval: 0,
            bRefresh: 0,
            bSynchAddress: 0,
            extra: std::ptr::null_mut(),
            extralen: 0,
        }
    }

    #[test]
    fn wrong_device_is_rejected() {
        let devices: Vec<*mut UsbDevice> = vec![];
        let result = select_target(&devices, |_| DeviceDescriptor::default());
        assert!(result.is_err(), "an empty bus must be rejected");
        assert!(result.unwrap_err().contains("no 345F:9132"));
    }

    #[test]
    fn two_matching_devices_are_rejected() {
        let a = std::ptr::null_mut();
        let b = std::ptr::null_mut();
        let devices: Vec<*mut UsbDevice> = vec![a, b];
        let result = select_target(&devices, |_| DeviceDescriptor {
            idVendor: TARGET_VID,
            idProduct: TARGET_PID,
            ..Default::default()
        });
        assert!(result.is_err(), "two matching devices must be rejected");
        assert!(result.unwrap_err().contains("exactly one"));
    }

    #[test]
    fn wrong_interface_class_is_rejected() {
        let bad = iface(DISPLAY_INTERFACE, 0x02);
        let err = check_interface_class(&bad).unwrap_err();
        assert!(err.contains("class is 0x02"), "{err}");
        let good = iface(DISPLAY_INTERFACE, VENDOR_CLASS);
        assert!(check_interface_class(&good).is_ok());
    }

    #[test]
    fn missing_endpoint_is_rejected() {
        let eps = vec![endpoint(0x01, 0x02)];
        let err = check_display_endpoint(&eps).unwrap_err();
        assert!(err.contains("endpoint 0x04 not present"), "{err}");
    }

    #[test]
    fn non_bulk_endpoint_is_rejected() {
        let eps = vec![endpoint(DISPLAY_ENDPOINT, 0x03)];
        let err = check_display_endpoint(&eps).unwrap_err();
        assert!(err.contains("transfer type is 3"), "{err}");
    }

    #[test]
    fn in_endpoint_is_rejected() {
        let eps = vec![endpoint(DISPLAY_ENDPOINT | 0x80, 0x02)];
        let err = check_display_endpoint(&eps).unwrap_err();
        assert!(err.contains("not an OUT endpoint"), "{err}");
    }

    #[test]
    fn correct_endpoint_is_accepted() {
        let eps = vec![endpoint(DISPLAY_ENDPOINT, 0x02)];
        let ok = check_display_endpoint(&eps).expect("bulk OUT endpoint must be accepted");
        let max_packet = ok.wMaxPacketSize;
        assert_eq!(max_packet, 512);
    }

    #[test]
    fn short_write_is_rejected() {
        let mut calls = 0;
        let mut write = |data: &[u8]| {
            calls += 1;
            Ok(data.len() - 1)
        };
        let err = write_frame_chunks(&mut write, &[0u8; 100], 50).unwrap_err();
        assert!(err.contains("short USB write"), "{err}");
        assert_eq!(calls, 1, "the write must stop at the first short chunk");
    }

    #[test]
    fn usb_error_is_propagated() {
        let mut write = |_: &[u8]| Err("usb_bulk_write returned -3".to_string());
        let err = write_frame_chunks(&mut write, &[0u8; 10], 10).unwrap_err();
        assert!(err.contains("usb_bulk_write"), "{err}");
    }

    #[test]
    fn zero_chunk_size_is_rejected() {
        let mut write = |_: &[u8]| Ok(0);
        let err = write_frame_chunks(&mut write, &[0u8; 10], 0).unwrap_err();
        assert!(err.contains("chunk size"), "{err}");
    }

    #[test]
    fn complete_write_reports_the_total() {
        let mut write = |data: &[u8]| Ok(data.len());
        let total = write_frame_chunks(&mut write, &[7u8; 460_816], 65_536).unwrap();
        assert_eq!(total, 460_816);
    }

    #[test]
    fn configuration_without_interfaces_is_rejected() {
        let mut config: ConfigDescriptor = unsafe { std::mem::zeroed() };
        config.bNumInterfaces = 0;
        let count = config.bNumInterfaces;
        assert!(check_config(&ConfigDescriptor {
            bNumInterfaces: count,
            ..config
        })
        .is_err());
    }

    #[test]
    fn missing_display_interface_is_rejected() {
        let interfaces = vec![iface(0, VENDOR_CLASS)];
        assert!(select_display_interface(&interfaces).is_err());
        let interfaces = vec![iface(0, VENDOR_CLASS), iface(3, VENDOR_CLASS)];
        let ok = select_display_interface(&interfaces).unwrap();
        assert_eq!(ok.bInterfaceNumber, 3);
    }
}
