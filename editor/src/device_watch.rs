//! Windows plug-and-play change signal only; never opens a device or runs a probe.
#[cfg(windows)]
mod platform {
    use std::{
        ffi::c_void,
        mem::{offset_of, size_of},
        ptr::{self, null, null_mut},
        slice,
        sync::atomic::{AtomicU32, Ordering},
    };
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINSTANCEENUMERATED,
        CM_NOTIFY_ACTION_DEVICEINSTANCEREMOVED, CM_NOTIFY_ACTION_DEVICEINSTANCESTARTED,
        CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_FLAG_ALL_DEVICE_INSTANCES,
        CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE, CM_Register_Notification, CM_Unregister_Notification,
        CR_SUCCESS, HCMNOTIFICATION, MAX_DEVICE_ID_LEN,
    };
    static SERIAL: AtomicU32 = AtomicU32::new(0);

    // The value is an opaque notification token, not a device handle. Only the
    // app stores the token; the callback doesn't borrow anything owned by it.
    pub struct Watcher(usize);

    impl Watcher {
        pub fn register() -> Self {
            let filter = CM_NOTIFY_FILTER {
                cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
                Flags: CM_NOTIFY_FILTER_FLAG_ALL_DEVICE_INSTANCES,
                FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                ..Default::default()
            };
            let mut token = null_mut();
            // SAFETY: Windows copies the filter. The callback is static and has no context pointer.
            let status = unsafe {
                CM_Register_Notification(&filter, null(), Some(on_notification), &mut token)
            };
            Self(if status == CR_SUCCESS {
                token as usize
            } else {
                0
            })
        }

        pub fn generation(&self) -> Option<u32> {
            (self.0 != 0).then(|| SERIAL.load(Ordering::SeqCst))
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            if self.0 != 0 {
                // Not called from a callback. Windows waits for pending callbacks.
                unsafe { CM_Unregister_Notification(self.0 as HCMNOTIFICATION) };
            }
        }
    }

    fn is_v360(id: &[u16]) -> bool {
        [
            br"USB\VID_345F&PID_9132\".as_slice(),
            br"USB\VID_345F&PID_9132&MI_03\".as_slice(),
        ]
        .into_iter()
        .any(|prefix| {
            id.len() >= prefix.len()
                && id.iter().zip(prefix).all(|(actual, expected)| {
                    u8::try_from(*actual).is_ok_and(|actual| actual.eq_ignore_ascii_case(expected))
                })
        })
    }

    unsafe extern "system" fn on_notification(
        _token: HCMNOTIFICATION,
        _context: *const c_void,
        action: CM_NOTIFY_ACTION,
        data: *const CM_NOTIFY_EVENT_DATA,
        size: u32,
    ) -> u32 {
        let header = offset_of!(CM_NOTIFY_EVENT_DATA, u);
        let size = size as usize;
        // DeviceInstance uses a variable-size UTF-16 tail. Do not assume full
        // union size; read only the fields covered by the callback byte count.
        if data.is_null()
            || size < header + size_of::<u16>()
            || !matches!(
                action,
                CM_NOTIFY_ACTION_DEVICEINSTANCEENUMERATED
                    | CM_NOTIFY_ACTION_DEVICEINSTANCESTARTED
                    | CM_NOTIFY_ACTION_DEVICEINSTANCEREMOVED
            )
        {
            return 0;
        }
        // SAFETY: Windows supplies a correctly aligned callback buffer with
        // size bytes, valid only for this call. We read the header and the
        // bounded DeviceInstance arm only when selected by the filter type.
        unsafe {
            if ptr::addr_of!((*data).FilterType).read() == CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE {
                let units = ((size - header) / size_of::<u16>()).min(MAX_DEVICE_ID_LEN as usize);
                let id = slice::from_raw_parts(data.cast::<u8>().add(header).cast::<u16>(), units);
                if is_v360(id) {
                    SERIAL.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn simulated_notifications_only_signal_target_arrival_start_and_removal() {
            #[repr(C)]
            struct Fixture {
                filter_type: i32,
                reserved: u32,
                id: [u16; 200],
            }
            let start = SERIAL.load(Ordering::SeqCst);
            let root = r"usb\vid_345f&pid_9132\test";
            let display = r"USB\VID_345F&PID_9132&MI_03\TEST";
            let irrelevant = r"USB\VID_345F&PID_9132&MI_00\TEST";
            let other = r"USB\VID_345F&PID_91320\TEST";
            let simulate =
                |id: &str, action: CM_NOTIFY_ACTION, filter_type: i32, truncated: bool| {
                    let mut event = Fixture {
                        filter_type,
                        reserved: 0,
                        id: [0; 200],
                    };
                    for (out, unit) in event.id.iter_mut().zip(id.encode_utf16()) {
                        *out = unit;
                    }
                    let offset = offset_of!(Fixture, id);
                    assert_eq!(offset, offset_of!(CM_NOTIFY_EVENT_DATA, u));
                    let size = offset + if truncated { 2 } else { (id.len() + 1) * 2 };
                    // No OS callbacks or device API are called by this test.
                    unsafe {
                        on_notification(
                            null_mut(),
                            null(),
                            action,
                            ptr::from_ref(&event).cast(),
                            size as u32,
                        )
                    };
                };
            simulate(
                irrelevant,
                CM_NOTIFY_ACTION_DEVICEINSTANCEENUMERATED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                false,
            );
            simulate(
                other,
                CM_NOTIFY_ACTION_DEVICEINSTANCEREMOVED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                false,
            );
            simulate(
                root,
                CM_NOTIFY_ACTION_DEVICEINSTANCESTARTED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                true,
            );
            simulate(root, CM_NOTIFY_ACTION_DEVICEINSTANCESTARTED, 0, false);
            simulate(root, -1, CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE, false);
            assert_eq!(SERIAL.load(Ordering::SeqCst), start);
            simulate(
                root,
                CM_NOTIFY_ACTION_DEVICEINSTANCEENUMERATED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                false,
            );
            simulate(
                display,
                CM_NOTIFY_ACTION_DEVICEINSTANCESTARTED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                false,
            );
            simulate(
                root,
                CM_NOTIFY_ACTION_DEVICEINSTANCEREMOVED,
                CM_NOTIFY_FILTER_TYPE_DEVICEINSTANCE,
                false,
            );
            assert_eq!(SERIAL.load(Ordering::SeqCst), start + 3);
        }
    }
}

#[cfg(windows)]
pub use platform::Watcher;

#[cfg(not(windows))]
pub struct Watcher;
#[cfg(not(windows))]
impl Watcher {
    pub fn register() -> Self {
        Self
    }
    pub fn generation(&self) -> Option<u32> {
        None
    }
}
