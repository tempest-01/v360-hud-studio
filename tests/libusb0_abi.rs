#![cfg(all(windows, target_arch = "x86_64"))]

#[allow(dead_code)]
#[path = "../src/libusb0.rs"]
mod libusb0;

use std::{fs, path::PathBuf, process::Command, time::SystemTime};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(&self.0) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn void_init_ignores_return_register_but_enumeration_reports_real_errors() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("valkyrie-usb0-abi-{}-{unique}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/libusb0_stub.rs");
    let dll = scratch.0.join("valkyrie_test_usb0_stub.dll");
    let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("--crate-type=cdylib")
        .arg("--edition=2024")
        .arg("-o")
        .arg(&dll)
        .arg(fixture)
        .output()
        .expect("run rustc for the no-device DLL fixture");
    assert!(
        output.status.success(),
        "compile no-device DLL fixture:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Only the generated stub is dynamically loaded. It never enumerates or opens USB.
    let lib = libusb0::LibUsb0::load(dll.to_str().unwrap()).unwrap();
    lib.init().expect("C void init has no negative status");
    assert_eq!(
        lib.device_list().unwrap_err(),
        "usb_find_busses returned -2"
    );
    assert_eq!(
        lib.device_list().unwrap_err(),
        "usb_find_devices returned -7"
    );
}
