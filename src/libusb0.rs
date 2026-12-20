//! Minimal FFI bindings for libusb0.dll (libusb-win32 1.x legacy API).
//!
//! This DLL exposes the pre-1.0 libusb-win32 interface: devices are reached
//! through `usb_find_busses` / `usb_find_devices` instead of
//! `usb_get_device_list`, and descriptors live inside the `usb_device`
//! structure rather than being fetched with a separate call.
//!
//! All structures are packed, matching the C headers.

use std::ffi::{c_char, c_int, c_uchar, c_uint, c_ulong};
use std::os::raw::c_void;

pub type UsbDeviceHandle = *mut c_void;

const PATH_MAX: usize = 511;

/// `struct usb_endpoint_descriptor` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct EndpointDescriptor {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bEndpointAddress: u8,
    pub bmAttributes: u8,
    pub wMaxPacketSize: u16,
    pub bInterval: u8,
    pub bRefresh: u8,
    pub bSynchAddress: u8,
    pub extra: *mut u8,
    pub extralen: c_int,
}

/// `struct usb_interface_descriptor` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct InterfaceDescriptor {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bInterfaceNumber: u8,
    pub bAlternateSetting: u8,
    pub bNumEndpoints: u8,
    pub bInterfaceClass: u8,
    pub bInterfaceSubClass: u8,
    pub bInterfaceProtocol: u8,
    pub iInterface: u8,
    pub endpoint: *mut EndpointDescriptor,
    pub extra: *mut u8,
    pub extralen: c_int,
}

/// `struct usb_interface` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Interface {
    pub altsetting: *mut InterfaceDescriptor,
    pub num_altsetting: c_int,
}

/// `struct usb_config_descriptor` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigDescriptor {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub wTotalLength: u16,
    pub bNumInterfaces: u8,
    pub bConfigurationValue: u8,
    pub iConfiguration: u8,
    pub bmAttributes: u8,
    pub bMaxPower: u8,
    pub interface: *mut Interface,
    pub extra: *mut u8,
    pub extralen: c_int,
}

/// `struct usb_device_descriptor` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DeviceDescriptor {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bcdUSB: u16,
    pub bDeviceClass: u8,
    pub bDeviceSubClass: u8,
    pub bDeviceProtocol: u8,
    pub bMaxPacketSize0: u8,
    pub idVendor: u16,
    pub idProduct: u16,
    pub bcdDevice: u16,
    pub iManufacturer: u8,
    pub iProduct: u8,
    pub iSerialNumber: u8,
    pub bNumConfigurations: u8,
}

/// `struct usb_device` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct UsbDevice {
    pub next: *mut UsbDevice,
    pub prev: *mut UsbDevice,
    pub filename: [c_char; PATH_MAX + 1],
    pub bus: *mut UsbBus,
    pub descriptor: DeviceDescriptor,
    pub config: *mut ConfigDescriptor,
    pub dev: *mut c_void,
    pub devnum: u8,
    pub num_children: u8,
    pub children: *mut *mut UsbDevice,
}

/// `struct usb_bus` (packed).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct UsbBus {
    pub next: *mut UsbBus,
    pub prev: *mut UsbBus,
    pub dirname: [c_char; PATH_MAX + 1],
    pub devices: *mut UsbDevice,
    pub location: u32,
    pub root_dev: *mut UsbDevice,
}

/// Endpoint transfer type, from `bmAttributes & 0x03`.
pub const TRANSFER_TYPE_MASK: u8 = 0x03;
pub const TRANSFER_TYPE_BULK: u8 = 0x02;

// libusb-win32's usb.h declares void usb_init(void) with the ordinary C ABI.
// A void function does not report a status in the return register.
type FnInit = unsafe extern "C" fn();
type FnFindBusses = unsafe extern "system" fn() -> c_int;
type FnFindDevices = unsafe extern "system" fn() -> c_int;
type FnOpen = unsafe extern "system" fn(*mut UsbDevice) -> UsbDeviceHandle;
type FnClose = unsafe extern "system" fn(UsbDeviceHandle) -> c_int;
type FnSetConfiguration = unsafe extern "system" fn(UsbDeviceHandle, c_int) -> c_int;
type FnClaimInterface = unsafe extern "system" fn(UsbDeviceHandle, c_int) -> c_int;
type FnReleaseInterface = unsafe extern "system" fn(UsbDeviceHandle, c_int) -> c_int;
type FnBulkWrite =
    unsafe extern "system" fn(UsbDeviceHandle, c_int, *mut c_char, c_int, c_int) -> c_int;

/// Resolved libusb0 entry points.
pub struct LibUsb0 {
    lib: libloading::Library,
}

impl LibUsb0 {
    /// Load `libusb0.dll` and resolve every symbol we use.
    pub fn load(path: &str) -> Result<Self, String> {
        let lib =
            unsafe { libloading::Library::new(path) }.map_err(|e| format!("failed to load {path}: {e}"))?;
        Ok(Self { lib })
    }

    fn sym<T: Copy>(&self, names: &[&str]) -> Result<T, String> {
        for name in names {
            let resolved = unsafe { self.lib.get::<T>(name.as_bytes()) };
            if let Ok(symbol) = resolved {
                return Ok(*symbol);
            }
        }
        Err(format!("none of these symbols exist in libusb0.dll: {names:?}"))
    }

    /// Initialise the library. Only symbol lookup can report an error here.
    pub fn init(&self) -> Result<(), String> {
        let f: FnInit = self.sym(&["usb_init"])?;
        unsafe { f() };
        Ok(())
    }

    /// Enumerate every attached USB device.
    ///
    /// libusb-win32 requires `usb_find_busses` before `usb_find_devices`;
    /// afterwards the bus list is walked manually.
    pub fn device_list(&self) -> Result<Vec<*mut UsbDevice>, String> {
        let find_busses: FnFindBusses = self.sym(&["usb_find_busses"])?;
        let find_devices: FnFindDevices = self.sym(&["usb_find_devices"])?;
        let rc = unsafe { find_busses() };
        if rc < 0 {
            return Err(format!("usb_find_busses returned {rc}"));
        }
        let rc = unsafe { find_devices() };
        if rc < 0 {
            return Err(format!("usb_find_devices returned {rc}"));
        }

        let mut devices = Vec::new();
        let get_busses: unsafe extern "system" fn() -> *mut UsbBus = self.sym(&["usb_get_busses"])?;
        let mut bus = unsafe { get_busses() };
        while !bus.is_null() {
            let mut device = unsafe { (*bus).devices };
            while !device.is_null() {
                devices.push(device);
                device = unsafe { (*device).next };
            }
            bus = unsafe { (*bus).next };
        }
        Ok(devices)
    }

    /// Copy the device descriptor out of the `usb_device` structure.
    pub fn descriptor(&self, device: *mut UsbDevice) -> DeviceDescriptor {
        unsafe { (*device).descriptor }
    }

    /// Bus location of the device, as reported by `usb_bus.location`.
    pub fn bus_location(&self, device: *mut UsbDevice) -> u32 {
        let bus = unsafe { (*device).bus };
        if bus.is_null() {
            0
        } else {
            unsafe { (*bus).location }
        }
    }

    /// Device address on the bus (`usb_device.devnum`).
    pub fn device_address(&self, device: *mut UsbDevice) -> u8 {
        unsafe { (*device).devnum }
    }

    /// Configuration descriptor plus every interface descriptor it carries.
    pub fn config_descriptor(
        &self,
        device: *mut UsbDevice,
    ) -> Result<(ConfigDescriptor, Vec<InterfaceDescriptor>), String> {
        let raw = unsafe { (*device).config };
        if raw.is_null() {
            return Err("device exposes no active configuration descriptor".to_string());
        }
        let config = unsafe { *raw };
        let mut interfaces = Vec::new();
        if !config.interface.is_null() {
            let slice = unsafe {
                std::slice::from_raw_parts(config.interface as *mut Interface, config.bNumInterfaces as usize)
            };
            for iface in slice {
                if iface.altsetting.is_null() || iface.num_altsetting <= 0 {
                    continue;
                }
                interfaces.push(unsafe { *iface.altsetting });
            }
        }
        Ok((config, interfaces))
    }

    /// Endpoint descriptors of one interface.
    pub fn endpoints(&self, interface: &InterfaceDescriptor) -> Vec<EndpointDescriptor> {
        if interface.endpoint.is_null() || interface.bNumEndpoints == 0 {
            return Vec::new();
        }
        unsafe {
            std::slice::from_raw_parts(interface.endpoint, interface.bNumEndpoints as usize)
        }
        .to_vec()
    }

    pub fn open(&self, device: *mut UsbDevice) -> Result<UsbDeviceHandle, String> {
        let f: FnOpen = self.sym(&["usb_open"])?;
        let handle = unsafe { f(device) };
        if handle.is_null() {
            return Err("usb_open returned a null handle".to_string());
        }
        Ok(handle)
    }

    /// Close the handle and report whether the library was reachable.
    pub fn close(&self, handle: UsbDeviceHandle) -> Result<(), String> {
        let f = self
            .sym::<FnClose>(&["usb_close"])
            .map_err(|error| format!("usb_close unavailable: {error}"))?;
        let rc = unsafe { f(handle) };
        if rc < 0 {
            return Err(format!("usb_close returned {rc}"));
        }
        Ok(())
    }

    pub fn set_configuration(
        &self,
        handle: UsbDeviceHandle,
        config: c_int,
    ) -> Result<(), String> {
        let f: FnSetConfiguration = self.sym(&["usb_set_configuration"])?;
        let rc = unsafe { f(handle, config) };
        if rc < 0 {
            return Err(format!("usb_set_configuration({config}) returned {rc}"));
        }
        Ok(())
    }

    pub fn claim_interface(
        &self,
        handle: UsbDeviceHandle,
        number: c_int,
    ) -> Result<(), String> {
        let f: FnClaimInterface = self.sym(&["usb_claim_interface"])?;
        let rc = unsafe { f(handle, number) };
        if rc < 0 {
            return Err(format!("usb_claim_interface({number}) returned {rc}"));
        }
        Ok(())
    }

    /// Release an interface and report the library's verdict instead of
    /// assuming success.
    pub fn release_interface(&self, handle: UsbDeviceHandle, number: c_int) -> Result<(), String> {
        let f = self
            .sym::<FnReleaseInterface>(&["usb_release_interface"])
            .map_err(|error| format!("usb_release_interface unavailable: {error}"))?;
        let rc = unsafe { f(handle, number) };
        if rc < 0 {
            return Err(format!("usb_release_interface({number}) returned {rc}"));
        }
        Ok(())
    }

    /// Bulk write. `timeout_ms` is passed through to libusb0.
    pub fn bulk_write(
        &self,
        handle: UsbDeviceHandle,
        endpoint: c_int,
        data: &[u8],
        timeout_ms: c_int,
    ) -> Result<usize, String> {
        let f: FnBulkWrite = self.sym(&["usb_bulk_write"])?;
        let rc = unsafe {
            f(
                handle,
                endpoint,
                data.as_ptr() as *mut c_char,
                data.len() as c_int,
                timeout_ms,
            )
        };
        if rc < 0 {
            return Err(format!("usb_bulk_write returned {rc}"));
        }
        Ok(rc as usize)
    }
}

/// Endpoint transfer type helper.
pub fn transfer_type(bm_attributes: u8) -> u8 {
    bm_attributes & TRANSFER_TYPE_MASK
}

/// True when the endpoint is an OUT endpoint.
pub fn is_out(address: u8) -> bool {
    address & 0x80 == 0
}

#[allow(dead_code)]
const _: Option<(c_uchar, c_uint, c_ulong)> = None;

