//! Locate the resource root that holds `assets/` and `config/`.
//!
//! Two build flavours:
//! - development (default): the compiled manifest directory, with an
//!   exe-relative search first so an unpacked tree still works;
//! - portable (`--features portable`): ONLY the executable's own directory is
//!   used. A package missing its assets must fail loudly instead of silently
//!   reading the machine it was built on.

use std::path::{Path, PathBuf};

/// Directory containing `assets/templates/default.jsonc`, if any.
fn looks_like_root(candidate: &Path) -> bool {
    candidate
        .join("assets")
        .join("templates")
        .join("default.jsonc")
        .is_file()
}

fn compiled_root() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if p.ends_with("editor") {
        p.parent().expect("editor project parent").to_path_buf()
    } else {
        p
    }
}

/// Directories beside the executable and up to two levels above it.
fn exe_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    for _ in 0..3 {
        let Some(current) = dir else { break };
        out.push(current.clone());
        dir = current.parent().map(Path::to_path_buf);
    }
    out
}

pub fn resource_root() -> PathBuf {
    if cfg!(feature = "portable") {
        // No upward search and no build-tree fallback: a portable package is
        // self-contained or it is broken, and callers surface that as an error.
        // There is no safe fallback in portable mode: refuse loudly instead.
        return exe_candidates()
            .into_iter()
            .next()
            .expect("portable build must resolve its own executable directory");
    }
    for candidate in exe_candidates() {
        if looks_like_root(&candidate) {
            return candidate;
        }
    }
    compiled_root()
}

/// Validate executable-relative resources before the editor starts or the
/// CLI handles a command. Non-portable builds must not pass package checks.
pub fn verify_portable_package() -> Result<(), String> {
    if !cfg!(feature = "portable") {
        return Err("This is not a portable build (--features portable is required).".into());
    }
    let root = resource_root();
    if !has_assets(&root) {
        return Err(format!(
            "Package assets missing beside {} (assets/templates/default.jsonc). Extract the entire package.",
            root.display(),
        ));
    }
    Ok(())
}

/// Check the compiled flavour without launching the editor, a bridge or USB.
pub fn flavour_check() -> Option<Result<(), String>> {
    let mut args = std::env::args_os().skip(1);
    let name = args.next()?;
    if args.next().is_some() {
        return None;
    }
    let wanted = match name.to_str()? {
        "--check-core-no-bridge" => "core",
        "--check-full-local" => "legacy",
        "--check-sensor-review-local" => "sensor-review",
        _ => return None,
    };
    let compiled = if cfg!(feature = "core-no-bridge") { "core" }
        else if cfg!(feature = "sensor-review") { "sensor-review" } else { "legacy" };
    Some(verify_portable_package().and_then(|()| {
        if compiled == wanted { Ok(()) } else { Err("Incorrect portable package flavour".into()) }
    }))
}

/// True when the assets needed for a usable package are present beside it.
pub fn has_assets(root: &Path) -> bool {
    looks_like_root(root)
}

/// The single Windows driver runtime path used by both streaming and read-only preflight.
pub const LIBUSB0_PATH: &str = r"C:\Windows\System32\libusb0.dll";
