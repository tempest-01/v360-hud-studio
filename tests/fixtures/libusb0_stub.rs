// No imports or USB calls. The x64 scratch return register intentionally looks
// like an error although the public C signature has no return value.
use std::{
    arch::naked_asm,
    ffi::c_int,
    sync::atomic::{AtomicBool, Ordering},
};

#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn usb_init() {
    naked_asm!("mov eax, -1", "ret");
}

static FIRST_ENUMERATION: AtomicBool = AtomicBool::new(true);

#[unsafe(no_mangle)]
pub extern "C" fn usb_find_busses() -> c_int {
    if FIRST_ENUMERATION.swap(false, Ordering::Relaxed) {
        -2
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn usb_find_devices() -> c_int {
    -7
}
