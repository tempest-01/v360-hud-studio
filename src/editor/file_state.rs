//! Filesystem state for the HUD editor. Keep `FileState` in Rust state. Only
//! pass a path returned by a native file picker to `open_selected`, and derive
//! the installation root for `open_personal` on the Rust side.

use crate::config::{self, ConfigReport, Diagnostic, MAX_CONFIG_BYTES, Node, NodeKind};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TEMPLATE: &str = include_str!("../../assets/templates/default.jsonc");
#[cfg(test)]
// A synthetic compatibility fixture; no prior personal template is distributed.
const LEGACY_TEMPLATE: &str = r#"{
  "version": 1,
  "nodes": [
    {"id": "example", "type": "image", "path": "../background.png", "width": 480, "height": 480}
  ]
}"#;
const BACKGROUND: &[u8] = include_bytes!("../../assets/background.png");
const TEMPLATE_IMAGE: &str = "../background.png";
const LEGACY_PERSONAL_IMAGE: &str = "../assets/background.png";
const PERSONAL_IMAGE: &str = "valkyrie-default-background.png";
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum FileError {
    Io(io::Error),
    TooLarge,
    Utf8,
    Invalid(Vec<Diagnostic>),
    UnsafePath(PathBuf),
    ReadOnlyTemplate(PathBuf),
    Conflict(PathBuf),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::TooLarge => write!(f, "configuration exceeds {MAX_CONFIG_BYTES} bytes"),
            Self::Utf8 => f.write_str("configuration must be UTF-8"),
            Self::Invalid(diagnostics) => {
                for (index, diagnostic) in diagnostics.iter().enumerate() {
                    if index > 0 {
                        f.write_str("\n")?;
                    }
                    diagnostic.fmt(f)?;
                }
                Ok(())
            }
            Self::UnsafePath(path) => {
                write!(f, "unsupported or out-of-scope path: {}", path.display())
            }
            Self::ReadOnlyTemplate(path) => {
                write!(f, "default template is read-only: {}", path.display())
            }
            Self::Conflict(path) => {
                write!(f, "file exists, changed, or is in use: {}", path.display())
            }
        }
    }
}

impl std::error::Error for FileError {}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// An open document and its exact last-observed text. There is no force-save
/// operation. After a conflict, open the document again before merging edits.
#[derive(Debug)]
pub struct FileState {
    directory: PathBuf,
    name: PathBuf,
    original: Option<String>,
    origin: Origin,
    picked_media: std::collections::BTreeSet<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
enum Origin {
    Personal,
    Selected,
    SelectedTemplate,
    Draft,
    DraftTarget,
}

const IMPORT_DIR: &str = "hud-imports";

/// Inferred from the selected graph node, never supplied by the picker caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportMedia { Png, Mp4 }

impl ImportMedia {
    pub fn extension(self) -> &'static str {
        match self { Self::Png => "png", Self::Mp4 => "mp4" }
    }
    fn bound(self) -> usize {
        match self { Self::Png => 16 * 1024 * 1024, Self::Mp4 => 32 * 1024 * 1024 }
    }
    fn accepts(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Mp4 => bytes.len() >= 12 && &bytes[4..8] == b"ftyp",
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RecentLayout {
    path: PathBuf,
    personal: bool,
}

const RECENT_FILE: &str = "editor-session.json";
const MAX_RECENT_BYTES: usize = 64 * 1024;

impl FileState {
    /// Open `config/hud.jsonc` beneath a trusted installation/project root, or
    /// start with the bundled template if it is absent. Opening does not write.
    pub fn open_personal(root: &Path) -> Result<Self, FileError> {
        let root = root.canonicalize()?;
        let directory = root.join("config");
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if !is_reparse(&metadata) && metadata.is_dir() => {
                Self::open_at(directory, "hud.jsonc".into(), Origin::Personal)
            }
            Ok(_) => Err(FileError::UnsafePath(directory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self {
                directory,
                name: "hud.jsonc".into(),
                original: None,
                origin: Origin::Personal,
                picked_media: Default::default(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// Open one existing `.jsonc` file selected in a native picker. The picker
    /// adapter must keep the path private from untrusted IPC callers.
    /// Open (or start) a layout file for the bundled generic template. The file
    /// name is fixed so an existing one is loaded instead of being overwritten.
    pub fn open_template_copy(root: &Path) -> Result<Self, FileError> {
        // Always the bundled generic template: an existing file with the same
        // name must never be silently served as the "default layout".
        let root = root.canonicalize()?;
        let directory = root.join("config");
        Ok(Self {
            directory,
            name: "untitled.jsonc".into(),
            original: None,
            origin: Origin::Draft,
            picked_media: Default::default(),
        })
    }

    pub fn requires_save_as(&self) -> bool {
        self.origin == Origin::Draft || self.origin == Origin::DraftTarget
    }

    pub fn new_save_target(path: &Path) -> Result<Self, FileError> {
        let name = path.file_name().filter(|name| valid_filename(name))
            .ok_or_else(|| FileError::UnsafePath(path.into()))?;
        let parent = path.parent().filter(|_| path.is_absolute())
            .ok_or_else(|| FileError::UnsafePath(path.into()))?;
        let _scope = lock_directory(parent)?;
        let directory = parent.canonicalize()?;
        let path = directory.join(name);
        if is_default_template_path(&path) { return Err(FileError::ReadOnlyTemplate(path)); }
        Ok(Self { directory, name: name.into(), original: None, origin: Origin::DraftTarget, picked_media: Default::default() })
    }

    pub fn remember_recent(&self, root: &Path) -> Result<(), FileError> {
        if self.is_template() || self.origin == Origin::SelectedTemplate { return Ok(()); }
        Self::validate(self.source())?;
        let _parent = lock_directory(root)?;
        let directory = root.join("config");
        match fs::create_dir(&directory) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let _scope = lock_directory(&directory)?;
        let path = directory.join(RECENT_FILE);
        let record = serde_json::to_string(&RecentLayout {
            path: self.path(), personal: self.origin == Origin::Personal,
        }).map_err(io::Error::other)?;
        if record.len() > MAX_RECENT_BYTES { return Err(FileError::TooLarge); }
        match open_regular(&path) {
            Ok(file) => {
                let previous = String::from_utf8(read_bounded(file, MAX_RECENT_BYTES)?).map_err(|_| FileError::Utf8)?;
                if previous == record { return Ok(()); }
                replace_transactionally(&path, &previous, &record)
            }
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                StagedFile::new(&directory, record.as_bytes())?.publish(&path, false)
            }
            Err(e) => Err(e),
        }
    }

    pub fn auto_stream(root: &Path) -> Result<bool, FileError> {
        let directory = root.join("config");
        let _scope = match lock_directory(&directory) {
            Ok(scope) => scope,
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        match open_regular(&directory.join("auto-stream.json")) {
            Ok(file) => serde_json::from_slice(&read_bounded(file, 64)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e).into()),
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn set_auto_stream(root: &Path, enabled: bool) -> Result<(), FileError> {
        let _parent = lock_directory(root)?;
        let directory = root.join("config");
        match fs::create_dir(&directory) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let _scope = lock_directory(&directory)?;
        let path = directory.join("auto-stream.json");
        let next = if enabled { "true" } else { "false" };
        match open_regular(&path) {
            Ok(file) => {
                let previous = String::from_utf8(read_bounded(file, 64)?).map_err(|_| FileError::Utf8)?;
                if previous == next { return Ok(()); }
                replace_transactionally(&path, &previous, next)
            }
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                StagedFile::new(&directory, next.as_bytes())?.publish(&path, false)
            }
            Err(e) => Err(e),
        }
    }

    pub fn reopen_recent(root: &Path) -> Result<Option<Self>, FileError> {
        let directory = root.join("config");
        let _scope = match lock_directory(&directory) {
            Ok(scope) => scope,
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let file = match open_regular(&directory.join(RECENT_FILE)) {
            Ok(file) => file,
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let record: RecentLayout = serde_json::from_slice(&read_bounded(file, MAX_RECENT_BYTES)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let parent = record.path.parent().filter(|_| record.path.is_absolute())
            .ok_or_else(|| FileError::UnsafePath(record.path.clone()))?;
        let _parent = lock_directory(parent)?;
        let file = if record.personal {
            let file = Self::open_personal(root)?;
            if file.path() != record.path || file.is_template() {
                return Err(FileError::Conflict(record.path));
            }
            file
        } else {
            Self::open_selected(&record.path)?
        };
        Self::validate(file.source())?;
        Ok(Some(file))
    }

    pub fn open_selected(path: &Path) -> Result<Self, FileError> {
        let name = path.file_name().filter(|name| valid_filename(name));
        let parent = path.parent().filter(|_| path.is_absolute());
        match (name, parent) {
            (Some(name), Some(parent)) => {
                Self::open_at(parent.canonicalize()?, name.into(), Origin::Selected)
            }
            _ => Err(FileError::UnsafePath(path.into())),
        }
    }

    fn open_at(directory: PathBuf, name: PathBuf, mut origin: Origin) -> Result<Self, FileError> {
        let _scope = lock_directory(&directory)?;
        let path = directory.join(&name);
        let original = match open_regular(&path) {
            Ok(file) => {
                // Resolve the filename too, so a Windows short-name alias cannot
                // turn the template into an editable document.
                if origin == Origin::Selected && is_default_template_path(&path.canonicalize()?) {
                    origin = Origin::SelectedTemplate;
                }
                Some(
                    String::from_utf8(read_bounded(file, MAX_CONFIG_BYTES)?)
                        .map_err(|_| FileError::Utf8)?,
                )
            }
            Err(FileError::Io(error))
                if origin == Origin::Personal && error.kind() == io::ErrorKind::NotFound =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            directory,
            name,
            original,
            origin,
            picked_media: Default::default(),
        })
    }

    fn permits_legacy_background(&self) -> bool {
        self.origin == Origin::Personal
            && self
                .original
                .as_deref()
                .and_then(|text| Self::validate(text).ok())
                .is_some_and(|report| images(&report).any(is_legacy_personal_image))
    }

    fn check_legacy_background(&self) -> Result<(), FileError> {
        let directory = self
            .directory
            .parent()
            .expect("config has a parent")
            .join("assets");
        let _scope = lock_directory(&directory)?;
        let path = directory.join("background.png");
        match read_bounded(open_regular(&path)?, BACKGROUND.len()) {
            Ok(bytes) if bytes == BACKGROUND => Ok(()),
            Ok(_) | Err(FileError::TooLarge) => Err(FileError::Conflict(path)),
            Err(error) => Err(error),
        }
    }

    pub fn source(&self) -> &str {
        self.original.as_deref().unwrap_or(TEMPLATE)
    }

    pub fn is_template(&self) -> bool {
        self.original.is_none()
    }

    /// Hold the authorized directory and saved file open while the caller
    /// assembles and atomically commits the applied scene snapshot.
    pub fn with_saved_guard<T>(&self, f: impl FnOnce(&str) -> Result<T, FileError>) -> Result<T, FileError> {
        let expected = self.original.as_deref().ok_or_else(|| FileError::Conflict(self.path()))?;
        let _scope = lock_directory(&self.directory)?;
        let file = open_regular(&self.path())?;
        let actual = read_bounded(&file, MAX_CONFIG_BYTES)?;
        if actual != expected.as_bytes() {
            return Err(FileError::Conflict(self.path()));
        }
        f(expected)
    }

    /// Bundled PNG for preview while the default template is open.
    pub fn template_background(&self) -> Option<&'static [u8]> {
        self.is_template().then_some(BACKGROUND)
    }

    /// Read a bounded PNG referenced by the validated preview. The renderer
    /// must consume the returned bytes and must not reopen the path itself.
    pub fn preview_png(&self, report: &ConfigReport, path: &Path) -> Result<Vec<u8>, FileError> {
        const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
        if !images(report).any(|reference| reference == path) {
            return Err(FileError::UnsafePath(path.into()));
        }
        // The bundled template alone may reference its canonical parent-relative backdrop.
        if (self.is_template() || self.origin == Origin::SelectedTemplate) && is_template_image(path) {
            return Ok(BACKGROUND.to_vec());
        }
        if is_legacy_personal_image(path) && self.permits_legacy_background() {
            self.check_legacy_background()?;
            return Ok(BACKGROUND.to_vec());
        }
        let relative = relative_png(path).ok_or_else(|| FileError::UnsafePath(path.into()))?;
        let path = self.directory.join(relative);
        #[cfg(windows)]
        {
            let _scope = lock_directory(path.parent().expect("asset has a parent"))?;
            let bytes = read_bounded(open_regular(&path)?, MAX_PNG_BYTES)?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(
                    io::Error::new(io::ErrorKind::InvalidData, "expected PNG signature").into(),
                );
            }
            Ok(bytes)
        }
        #[cfg(not(windows))]
        {
            let _ = MAX_PNG_BYTES;
            Err(FileError::UnsafePath(path))
        }
    }

    pub fn media_picker_directory(&self) -> &Path { &self.directory }

    /// Only called with the exact file returned by the native dialog. Copy it
    /// under the open layout capability; never place an absolute path in JSONC.
    pub fn import_picked_media(&mut self, picked: &Path, kind: ImportMedia) -> Result<String, FileError> {
        let parent = picked.parent().filter(|_| picked.is_absolute())
            .ok_or_else(|| FileError::UnsafePath(picked.into()))?;
        #[cfg(windows)]
        {
            use std::path::Prefix;
            if !matches!(picked.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) {
                return Err(FileError::UnsafePath(picked.into()));
            }
        }
        if !picked.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(kind.extension())) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("只能选择 .{} 素材", kind.extension())).into());
        }
        if self.origin == Origin::SelectedTemplate {
            return Err(FileError::ReadOnlyTemplate(self.path()));
        }
        let _source = lock_directory(parent)?;
        let bytes = read_bounded(open_regular(picked)?, kind.bound())?;
        if !kind.accepts(&bytes) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("文件不是有效的 {} 素材", kind.extension().to_uppercase())).into());
        }

        // A new bundled draft may not have a config directory until it claims
        // this explicit local write. Existing user layouts keep their own root.
        let _parent = if self.original.is_none() && matches!(self.origin, Origin::Draft | Origin::Personal) {
            let lock = lock_directory(self.directory.parent().expect("config has parent"))?;
            create_child_dir(&self.directory)?;
            Some(lock)
        } else { None };
        let _layout = lock_directory(&self.directory)?;
        let dir = self.directory.join(IMPORT_DIR);
        create_child_dir(&dir)?;
        let _imports = lock_directory(&dir)?;
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        for _ in 0..16 {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let name = format!("media-{clock}-{}-{id}.{}", std::process::id(), kind.extension());
            let target = dir.join(&name);
            if target.exists() { continue; }
            // No replace flag: a collision (including another process) can
            // never overwrite a user file or an already applied asset.
            match StagedFile::new(&dir, &bytes)?.publish(&target, false) {
                Ok(()) => {
                    let relative = format!("{IMPORT_DIR}/{name}");
                    self.picked_media.insert(PathBuf::from(&relative));
                    return Ok(relative);
                }
                Err(FileError::Conflict(_)) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "无法为素材分配新文件名").into())
    }

    /// Save As keeps only assets explicitly picked in this draft and still
    /// referenced by the text. An existing destination is never overwritten.
    pub fn copy_picked_media_for_save_as(&self, target: &Self, source: &str) -> Result<(), FileError> {
        if self.directory == target.directory || self.picked_media.is_empty() { return Ok(()); }
        let report = Self::validate(source)?;
        let chosen: std::collections::BTreeSet<_> = images(&report).chain(video_paths(&report))
            .filter_map(|p| p.to_str().map(|v| PathBuf::from(v.replace('\\', "/"))))
            .filter(|p| self.picked_media.contains(p))
            .collect();
        if chosen.is_empty() { return Ok(()); }
        let _source = lock_directory(&self.directory.join(IMPORT_DIR))?;
        let _destination = lock_directory(&target.directory)?;
        let dir = target.directory.join(IMPORT_DIR);
        create_child_dir(&dir)?;
        let _imports = lock_directory(&dir)?;
        for relative in chosen {
            let src = self.directory.join(&relative);
            let dst = target.directory.join(&relative);
            let kind = if src.extension().is_some_and(|v| v.eq_ignore_ascii_case("png")) {
                ImportMedia::Png
            } else { ImportMedia::Mp4 };
            let bytes = read_bounded(open_regular(&src)?, kind.bound())?;
            if !kind.accepts(&bytes) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "已选素材发生变化").into());
            }
            match open_regular(&dst) {
                Ok(file) => {
                    match read_bounded(file, kind.bound()) {
                        Ok(current) if current == bytes => (),
                        Ok(_) | Err(FileError::TooLarge) => return Err(FileError::Conflict(dst)),
                        Err(error) => return Err(error),
                    }
                }
                Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    StagedFile::new(&dir, &bytes)?.publish(&dst, false)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(&self.name)
    }

    pub fn preview_mp4(&self, report: &ConfigReport, relative: &Path) -> Result<Vec<u8>, FileError> {
        const MAX_MP4: usize = 32 * 1024 * 1024;
        if !video_paths(report).any(|path| path == relative) {
            return Err(FileError::UnsafePath(relative.into()));
        }
        let text = relative.to_str().ok_or(FileError::Utf8)?.replace('\\', "/");
        if !text.to_ascii_lowercase().ends_with(".mp4") {
            return Err(FileError::UnsafePath(relative.into()));
        }
        let surrogate = PathBuf::from(format!("{}.png", &text[..text.len() - 4]));
        relative_png(&surrogate).ok_or_else(|| FileError::UnsafePath(relative.into()))?;
        let relative = PathBuf::from(text);
        check_asset(&self.directory, &relative)?;
        let path = self.directory.join(relative);
        #[cfg(windows)]
        {
            let _scope = lock_directory(path.parent().expect("video path has parent"))?;
            let bytes = read_bounded(open_regular(&path)?, MAX_MP4)?;
            if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid MP4 signature").into());
            }
            Ok(bytes)
        }
        #[cfg(not(windows))]
        { let _ = MAX_MP4; Err(FileError::UnsafePath(path)) }
    }

    /// Parse and validate with the same schema as the HUD, including all
    /// diagnostics for partially valid layouts. No files are opened here.
    pub fn validate(source: &str) -> Result<ConfigReport, FileError> {
        if source.len() > MAX_CONFIG_BYTES {
            return Err(FileError::TooLarge);
        }
        let report = config::parse_jsonc(source)
            .map_err(|diagnostic| FileError::Invalid(vec![diagnostic]))?;
        if !report.diagnostics.is_empty() {
            return Err(FileError::Invalid(report.diagnostics));
        }
        Ok(report)
    }

    /// Validate and save. Return the literal committed text so the editor can
    /// update its buffer after the template's image path is migrated.
    pub fn save(&mut self, source: &str) -> Result<&str, FileError> {
        self.save_inner(source, false)
    }

    pub fn save_editor_draft(&mut self, source: &str) -> Result<&str, FileError> {
        self.save_inner(source, true)
    }

    fn save_inner(&mut self, source: &str, allow_missing: bool) -> Result<&str, FileError> {
        if self.origin == Origin::SelectedTemplate {
            return Err(FileError::ReadOnlyTemplate(self.path()));
        }
        let mut report = Self::validate(source)?;
        let migrate_template = self.is_template() && images(&report).any(is_template_image);
        let migrate_legacy =
            self.permits_legacy_background() && images(&report).any(is_legacy_personal_image);
        if migrate_legacy {
            self.check_legacy_background()?;
        }
        let migrate = migrate_template || migrate_legacy;
        let replacement;
        let source = if migrate {
            replacement = migrate_background_path(
                source,
                if migrate_legacy {
                    is_legacy_personal_image
                } else {
                    is_template_image
                },
            );
            report = Self::validate(&replacement)?;
            &replacement
        } else {
            source
        };
        let assets: Vec<_> = images(&report)
            .map(|path| relative_png(path).ok_or_else(|| FileError::UnsafePath(path.to_owned())))
            .collect::<Result<_, _>>()?;

        // Only a new personal layout may create the fixed config directory.
        let creating = self.original.is_none();
        let _parent = if creating && matches!(self.origin, Origin::Personal | Origin::Draft) {
            let parent = lock_directory(self.directory.parent().expect("config has a parent"))?;
            match fs::create_dir(&self.directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            Some(parent)
        } else {
            None
        };
        let _scope = lock_directory(&self.directory)?;
        let path = self.path();
        if creating {
            match fs::symlink_metadata(&path) {
                Ok(_) => return Err(FileError::Conflict(path)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for asset in &assets {
            if !migrate || asset != Path::new(PERSONAL_IMAGE) {
                match check_asset(&self.directory, asset) {
                    Err(FileError::Io(e)) if allow_missing && e.kind()==io::ErrorKind::NotFound => {}
                    other => other?,
                }
            }
        }
        if let Some(expected) = self.original.as_deref() {
            let file = match open_regular(&path) {
                Ok(file) => file,
                Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound || is_sharing_error(&e) => {
                    return Err(FileError::Conflict(path));
                }
                Err(error) => return Err(error),
            };
            match read_bounded(&file, MAX_CONFIG_BYTES) {
                Ok(bytes) if bytes == expected.as_bytes() => {}
                Ok(_) | Err(FileError::TooLarge) => return Err(FileError::Conflict(path)),
                Err(error) => return Err(error),
            }
            if migrate {
                install_background(&self.directory)?;
            }
            drop(file);
            replace_transactionally(&path, expected, source)?;
        } else {
            let saved_origin = match self.origin {
                Origin::Draft | Origin::Personal => Origin::Personal,
                Origin::DraftTarget => Origin::Selected,
                _ => return Err(FileError::Conflict(path)),
            };
            let config = StagedFile::new(&self.directory, source.as_bytes())?;
            if migrate {
                // A retry may reuse a byte-identical background from a prior failed publish.
                install_background(&self.directory)?;
            }
            config.publish(&path, false)?;
            self.origin = saved_origin;
        }
        self.original = Some(source.to_owned());
        Ok(self.source())
    }
}

fn is_default_template_path(path: &Path) -> bool {
    let mut components = path.components().rev();
    ["default.jsonc", "templates", "assets"].iter().all(|expected| {
        matches!(components.next(), Some(Component::Normal(name)) if name.eq_ignore_ascii_case(OsStr::new(expected)))
    })
}

fn valid_filename(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc"))
        && name
            .chars()
            .all(|c| !c.is_control() && !matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        && !reserved_name(name)
}

fn reserved_name(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        base.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn relative_png(path: &Path) -> Option<PathBuf> {
    let path = path.to_str()?.replace('\\', "/");
    if path
        .split('/')
        .any(|part| part == ".." || reserved_name(part))
    {
        return None;
    }
    let path = PathBuf::from(path);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return None;
    }
    Some(
        path.components()
            .filter(|part| matches!(part, Component::Normal(_)))
            .collect(),
    )
}

fn check_asset(directory: &Path, relative: &Path) -> Result<(), FileError> {
    let path = directory.join(relative);
    let mut current = directory.to_owned();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        current.push(component);
        let meta = fs::symlink_metadata(&current)?;
        let expected_type = if components.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if is_reparse(&meta) || !expected_type {
            return Err(FileError::UnsafePath(path));
        }
    }
    Ok(())
}

fn images(report: &ConfigReport) -> impl Iterator<Item = &Path> {
    fn collect<'a>(nodes: &'a [Node], paths: &mut Vec<&'a Path>) {
        for node in nodes {
            match &node.kind {
                NodeKind::Image { path, .. } => paths.push(path),
                NodeKind::Group { children } => collect(children, paths),
                // Each fragment definition is visited once below, even if unused.
                _ => {}
            }
        }
    }
    let mut paths = Vec::new();
    collect(report.config.background_media.as_slice(), &mut paths);
    collect(&report.config.nodes, &mut paths);
    for definition in report.config.fragments.values() {
        collect(definition, &mut paths);
    }
    paths.into_iter()
}

fn video_paths(report: &ConfigReport) -> impl Iterator<Item = &Path> {
    fn collect<'a>(nodes: &'a [Node], paths: &mut Vec<&'a Path>) {
        for node in nodes {
            match &node.kind {
                NodeKind::Video { path, .. } => paths.push(path),
                NodeKind::Group { children } | NodeKind::Fragment { children, .. } => collect(children, paths),
                _ => {}
            }
        }
    }
    let mut paths = Vec::new();
    collect(report.config.background_media.as_slice(), &mut paths);
    collect(&report.config.nodes, &mut paths);
    for definition in report.config.fragments.values() { collect(definition, &mut paths); }
    paths.into_iter()
}

fn is_template_image(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text.replace('\\', "/") == TEMPLATE_IMAGE)
}

// The input has already passed JSONC and schema validation. Scan strings and
// punctuation in byte order, skipping comments, so only a `path` value can
// change. serde_json decodes escaped field names and path strings.
fn is_legacy_personal_image(path: &Path) -> bool {
    path.as_os_str() == OsStr::new(LEGACY_PERSONAL_IMAGE)
}

fn migrate_background_path(source: &str, matches_image: fn(&Path) -> bool) -> String {
    let bytes = source.as_bytes();
    let mut start = 0;
    let mut cursor = 0;
    let mut result = String::with_capacity(source.len());
    let mut path_key = false;
    let mut path_value = false;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'/' if bytes[cursor..].starts_with(b"//") => {
                cursor += 2;
                while cursor < bytes.len() && !matches!(bytes[cursor], b'\r' | b'\n') {
                    cursor += 1;
                }
            }
            b'/' if bytes[cursor..].starts_with(b"/*") => {
                cursor += 2;
                while !bytes[cursor..].starts_with(b"*/") {
                    cursor += 1;
                }
                cursor += 2;
            }
            b'"' => {
                let token = cursor;
                cursor += 1;
                while bytes[cursor] != b'"' {
                    cursor += if bytes[cursor] == b'\\' { 2 } else { 1 };
                }
                cursor += 1;
                let value = serde_json::from_str::<String>(&source[token..cursor])
                    .expect("string token already parsed");
                if path_value && matches_image(Path::new(&value)) {
                    result.push_str(&source[start..token]);
                    result.push('"');
                    result.push_str(PERSONAL_IMAGE);
                    result.push('"');
                    start = cursor;
                }
                path_key = value == "path";
                path_value = false;
            }
            b':' => {
                path_value = path_key;
                path_key = false;
                cursor += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' => cursor += 1,
            _ => {
                path_key = false;
                path_value = false;
                cursor += 1;
            }
        }
    }
    result.push_str(&source[start..]);
    result
}

fn is_reparse(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn open_regular(path: &Path) -> Result<File, FileError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(FileError::UnsafePath(path.into()));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1).custom_flags(0x0020_0000); // FILE_SHARE_READ, OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(FileError::UnsafePath(path.into()));
    }
    Ok(file)
}

fn lock_directory(path: &Path) -> Result<Vec<File>, FileError> {
    let mut handles = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = OpenOptions::new();
        // FILE_READ_ATTRIBUTES, SHARE_READ | SHARE_WRITE, BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        options
            .access_mode(0x80)
            .share_mode(3)
            .custom_flags(0x0220_0000);
        let ancestors: Vec<_> = path.ancestors().collect();
        for directory in ancestors.into_iter().rev() {
            let handle = options.open(directory)?;
            let meta = handle.metadata()?;
            if !meta.is_dir() || is_reparse(&meta) {
                return Err(FileError::UnsafePath(directory.into()));
            }
            handles.push(handle);
        }
    }
    #[cfg(not(windows))]
    {
        if path.canonicalize()? != path {
            return Err(FileError::UnsafePath(path.into()));
        }
        handles.push(File::open(path)?);
    }
    Ok(handles)
}

fn create_child_dir(path: &Path) -> Result<(), FileError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        // Callers then lock and validate the actual directory before use.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn read_bounded(file: impl Read, limit: usize) -> Result<Vec<u8>, FileError> {
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(FileError::TooLarge);
    }
    Ok(bytes)
}

fn install_background(directory: &Path) -> Result<(), FileError> {
    let path = directory.join(PERSONAL_IMAGE);
    match open_regular(&path) {
        Ok(file) => {
            return match read_bounded(file, BACKGROUND.len()) {
                Ok(bytes) if bytes == BACKGROUND => Ok(()),
                Ok(_) | Err(FileError::TooLarge) => Err(FileError::Conflict(path)),
                Err(error) => Err(error),
            };
        }
        Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    StagedFile::new(directory, BACKGROUND)?.publish(&path, false)
}

/// Publish the editor's settings in one step so a second process cannot read
/// a partially written JSON file while reloading its video decoder.
pub(crate) fn save_editor_settings(path: &Path, bytes: &[u8]) -> Result<(), FileError> {
    let parent = path.parent().expect("editor settings path has a parent");
    fs::create_dir_all(parent)?;
    let staged = StagedFile::new(parent, bytes)?;
    #[cfg(windows)]
    return staged.publish(path, true);
    #[cfg(not(windows))]
    return Ok(fs::rename(&staged.path, path)?);
}

struct StagedFile {
    path: PathBuf,
    file: Option<File>,
}

impl StagedFile {
    fn new(directory: &Path, bytes: &[u8]) -> Result<Self, FileError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x4001_0000).share_mode(0); // GENERIC_WRITE | DELETE
        }
        for _ in 0..32 {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(".valkyrie-{}-{id}.tmp", std::process::id()));
            match options.open(&path) {
                Ok(mut file) => {
                    let mut pending = Self { path, file: None };
                    let written = file.write_all(bytes).and_then(|()| file.sync_all());
                    pending.file = Some(file);
                    written?;
                    return Ok(pending);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate editor temporary file",
        )
        .into())
    }

    fn publish(self, destination: &Path, replace: bool) -> Result<(), FileError> {
        #[cfg(windows)]
        let result = rename_windows(
            self.file.as_ref().expect("staged file is open"),
            destination,
            replace,
        );
        #[cfg(not(windows))]
        let result = if replace {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "safe replacement of an existing config requires Windows",
            ))
        } else {
            fs::hard_link(&self.path, destination)
        };
        match result {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists || is_sharing_error(&error) =>
            {
                Err(FileError::Conflict(destination.into()))
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn is_sharing_error(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(not(windows))]
fn replace_transactionally(_path: &Path, _expected: &str, _source: &str) -> Result<(), FileError> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "transactional replacement requires Windows TxF",
    )
    .into())
}

#[cfg(windows)]
fn replace_transactionally(path: &Path, expected: &str, source: &str) -> Result<(), FileError> {
    use std::ffi::c_void;
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    type Handle = *mut c_void;

    #[link(name = "ktmw32")]
    unsafe extern "system" {
        fn CreateTransaction(
            attrs: Handle,
            uow: Handle,
            options: u32,
            level: u32,
            flags: u32,
            timeout: u32,
            description: *const u16,
        ) -> Handle;
        fn CommitTransaction(transaction: Handle) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileTransactedW(
            name: *const u16,
            access: u32,
            share: u32,
            attrs: Handle,
            disposition: u32,
            flags: u32,
            template: Handle,
            transaction: Handle,
            version: Handle,
            extended: Handle,
        ) -> Handle;
        fn DeleteFileTransactedW(name: *const u16, transaction: Handle) -> i32;
        fn MoveFileTransactedW(
            from: *const u16,
            to: *const u16,
            progress: Handle,
            data: Handle,
            flags: u32,
            transaction: Handle,
        ) -> i32;
    }
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    fn last_error(path: &Path) -> FileError {
        let error = io::Error::last_os_error();
        if is_sharing_error(&error)
            || error.kind() == io::ErrorKind::NotFound
            || matches!(error.raw_os_error(), Some(6800))
        {
            FileError::Conflict(path.into())
        } else {
            error.into()
        }
    }
    fn owned(handle: Handle, path: &Path) -> Result<OwnedHandle, FileError> {
        if handle as isize == -1 || handle.is_null() {
            return Err(last_error(path));
        }
        // SAFETY: successful APIs here return owned, closeable handles.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
    let null = std::ptr::null_mut();
    let destination = wide(path);
    let directory = path.parent().expect("config has a parent");
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let stage = directory.join(format!(".valkyrie-{}-{id}.tmp", std::process::id()));
    let stage_path = wide(&stage);
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_NEW: u32 = 1;
    // Windows rolls back the transaction when its last handle closes unless
    // commit has succeeded. Opening with DELETE enlists the destination as a
    // transactional writer before reading it, excluding conflicting writes.
    // SAFETY: all optional pointers are null and UTF-16 paths are terminated.
    let transaction = owned(
        unsafe { CreateTransaction(null, null, 0, 0, 0, 0, std::ptr::null()) },
        path,
    )?;
    let tx = transaction.as_raw_handle();
    const GENERIC_READ: u32 = 0x8000_0000;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_ALL: u32 = 7;
    const OPEN_EXISTING: u32 = 3;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let handle = owned(
        unsafe {
            CreateFileTransactedW(
                destination.as_ptr(),
                GENERIC_READ | DELETE,
                SHARE_ALL,
                null,
                OPEN_EXISTING,
                OPEN_REPARSE_POINT,
                null,
                tx,
                null,
                null,
            )
        },
        path,
    )?;
    let file = File::from(handle);
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(FileError::UnsafePath(path.into()));
    }
    match read_bounded(&file, MAX_CONFIG_BYTES) {
        Ok(bytes) if bytes == expected.as_bytes() => {}
        Ok(_) | Err(FileError::TooLarge) => return Err(FileError::Conflict(path.into())),
        Err(error) => return Err(error),
    }
    // SAFETY: the paths, transaction handle, and destination guard remain
    // alive throughout the call; progress callback and user data are absent.
    let staged_handle = owned(
        unsafe {
            CreateFileTransactedW(
                stage_path.as_ptr(),
                GENERIC_WRITE,
                SHARE_ALL,
                null,
                CREATE_NEW,
                OPEN_REPARSE_POINT,
                null,
                tx,
                null,
                null,
            )
        },
        &stage,
    )?;
    let mut staged_file = File::from(staged_handle);
    staged_file.write_all(source.as_bytes())?;
    staged_file.sync_all()?;
    drop(staged_file);
    if unsafe { DeleteFileTransactedW(destination.as_ptr(), tx) } == 0 {
        return Err(last_error(path));
    }
    drop(file);
    if unsafe { MoveFileTransactedW(stage_path.as_ptr(), destination.as_ptr(), null, null, 0, tx) }
        == 0
    {
        return Err(last_error(path));
    }
    if unsafe { CommitTransaction(tx) } == 0 {
        return Err(last_error(path));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str =
        "\u{feff}{\r\n  // preserve these bytes\r\n  \"version\": 1, \"nodes\": [],\r\n}\r\n";
    const EDIT: &str = "{\"version\":1,\"nodes\":[],\"mask\":\"none\"}\n";

    #[test]
    fn s5_save_target_never_replaces_existing_bytes() {
        let dir = TestDir::new();
        let path = dir.0.join("selected layout.jsonc");
        let mut target = FileState::new_save_target(&path).unwrap();
        target.save(TEXT).unwrap();
        let fixture = fs::read(&path).unwrap();
        let mut conflict = FileState::new_save_target(&path).unwrap();
        assert!(matches!(conflict.save(EDIT), Err(FileError::Conflict(_))));
        assert_eq!(fs::read(&path).unwrap(), fixture);
        assert_eq!(fixture, TEXT.as_bytes());
    }

    #[cfg(windows)]
    #[test]
    fn s5_auto_stream_setting_defaults_off_and_is_independent() {
        let dir = TestDir::new();
        assert!(!FileState::auto_stream(&dir.0).unwrap());
        let mut file = FileState::open_personal(&dir.0).unwrap();
        file.save(EDIT).unwrap();
        file.remember_recent(&dir.0).unwrap();
        let session = dir.0.join("config").join(RECENT_FILE);
        let before = fs::read(&session).unwrap();
        FileState::set_auto_stream(&dir.0, true).unwrap();
        assert!(FileState::auto_stream(&dir.0).unwrap());
        FileState::set_auto_stream(&dir.0, false).unwrap();
        assert!(!FileState::auto_stream(&dir.0).unwrap());
        assert_eq!(fs::read(&session).unwrap(), before);
    }

    #[test]
    fn s5_recent_layout_keeps_native_path_and_personal_origin() {
        let dir = TestDir::new();
        assert!(FileState::reopen_recent(&dir.0).unwrap().is_none());
        let mut file = FileState::open_personal(&dir.0).unwrap();
        file.save(EDIT).unwrap();
        file.remember_recent(&dir.0).unwrap();
        let recent = FileState::reopen_recent(&dir.0).unwrap().unwrap();
        assert_eq!(recent.path(), file.path());
        assert_eq!(recent.origin, Origin::Personal);
        assert_eq!(recent.source(), EDIT);
        fs::write(dir.0.join("config").join(RECENT_FILE), vec![b'x'; MAX_RECENT_BYTES + 1]).unwrap();
        assert!(matches!(FileState::reopen_recent(&dir.0), Err(FileError::TooLarge)));
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            loop {
                let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("valkyrie-editor-test-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path.canonicalize().unwrap()),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn picked_media_save_as_migrates_only_referenced_choices_without_overwrite() {
        let original = TestDir::new();
        let outside = TestDir::new();
        let destination = TestDir::new();
        let mut draft = FileState::open_template_copy(&original.0).unwrap();
        let png = outside.0.join("sample.png");
        fs::write(&png, BACKGROUND).unwrap();
        let keep = draft.import_picked_media(&png, ImportMedia::Png).unwrap();
        let unused = draft.import_picked_media(&png, ImportMedia::Png).unwrap();
        assert_ne!(keep, unused);
        assert_eq!(fs::read(&png).unwrap(), BACKGROUND);
        let mut file = FileState::new_save_target(&destination.0.join("saved.jsonc")).unwrap();
        let text = serde_json::json!({"version":1,"nodes":[{"id":"layer","type":"image","path":keep,"width":32,"height":32}]}).to_string();
        draft.copy_picked_media_for_save_as(&file, &text).unwrap();
        assert_eq!(fs::read(destination.0.join(&keep)).unwrap(), BACKGROUND);
        assert!(!destination.0.join(&unused).exists());
        assert!(!file.path().exists());
        draft.copy_picked_media_for_save_as(&file, &text).unwrap(); // Idempotent retry.
        assert_eq!(file.save(&text).unwrap(), text);
        fs::write(destination.0.join(&keep), b"do not overwrite me").unwrap();
        assert!(matches!(draft.copy_picked_media_for_save_as(&file, &text), Err(FileError::Conflict(_))));
        assert_eq!(fs::read(destination.0.join(&keep)).unwrap(), b"do not overwrite me");
    }

    #[cfg(windows)]
    #[test]
    fn source_round_trips_and_repeated_saves_replace_atomically() {
        let dir = TestDir::new();
        let path = dir.0.join("chosen.jsonc");
        fs::write(&path, TEXT).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        assert_eq!(state.source(), TEXT);
        assert_eq!(state.save(EDIT).unwrap(), EDIT);
        assert_eq!(state.save(TEXT).unwrap(), TEXT);
        assert_eq!(fs::read(&path).unwrap(), TEXT.as_bytes());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn template_save_migrates_only_the_background_path() {
        let dir = TestDir::new();
        let mut state = FileState::open_personal(&dir.0).unwrap();
        assert!(!state.path().exists());
        assert_eq!(state.source(), TEMPLATE);
        let template = LEGACY_TEMPLATE.replace(
            "\"path\": \"../background.png\"",
            "\"pa\\u0074h\": /* ../background.png */ \"..\\/background.png\"",
        );
        let template_report = FileState::validate(&template).unwrap();
        let refs: Vec<_> = images(&template_report).map(Path::to_path_buf).collect();
        assert!(refs.iter().any(|path| is_template_image(path)), "expected bundled backdrop reference, got {refs:?}");
        let expected = template.replace("\"..\\/background.png\"", "\"valkyrie-default-background.png\"");
        assert_eq!(state.preview_png(&template_report, Path::new(TEMPLATE_IMAGE)).unwrap(), BACKGROUND);
        assert_eq!(state.save(&template).unwrap(), expected);
        assert!(!state.is_template());
        #[cfg(windows)]
        {
            let report = FileState::validate(state.source()).unwrap();
            assert_eq!(
                state
                    .preview_png(&report, Path::new(PERSONAL_IMAGE))
                    .unwrap(),
                BACKGROUND
            );
            assert!(matches!(
                state.preview_png(&report, Path::new("unreferenced.png")),
                Err(FileError::UnsafePath(_))
            ));
        }
        assert_eq!(
            fs::read_dir(state.path().parent().unwrap())
                .unwrap()
                .count(),
            2
        );
        assert_eq!(fs::read(state.path()).unwrap(), expected.as_bytes());
        assert_eq!(
            fs::read(dir.0.join("config").join(PERSONAL_IMAGE)).unwrap(),
            BACKGROUND
        );
    }

    #[test]
    fn selected_default_template_is_read_only() {
        let dir = TestDir::new();
        let templates = dir.0.join("assets").join("templates");
        fs::create_dir_all(&templates).unwrap();
        let path = templates.join("default.jsonc");
        fs::write(&path, TEMPLATE).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        let report = FileState::validate(state.source()).unwrap();
        assert!(report.diagnostics.is_empty());
        assert!(matches!(state.save(EDIT), Err(FileError::ReadOnlyTemplate(_))));
        assert_eq!(fs::read(&path).unwrap(), TEMPLATE.as_bytes());
        assert!(matches!(state.preview_png(&report, Path::new(TEMPLATE_IMAGE)), Err(FileError::UnsafePath(_))));
        fs::write(&path, LEGACY_TEMPLATE).unwrap();
        let mut legacy = FileState::open_selected(&path).unwrap();
        let report = FileState::validate(legacy.source()).unwrap();
        assert_eq!(legacy.preview_png(&report, Path::new(TEMPLATE_IMAGE)).unwrap(), BACKGROUND);
        assert!(matches!(legacy.save(EDIT), Err(FileError::ReadOnlyTemplate(_))));
        assert_eq!(fs::read(&path).unwrap(), LEGACY_TEMPLATE.as_bytes());
    }

    #[test]
    fn legacy_personal_background_requires_exact_reference_and_matching_resource() {
        let dir = TestDir::new();
        let config = dir.0.join("config");
        let assets = dir.0.join("assets");
        fs::create_dir(&config).unwrap();
        fs::create_dir(&assets).unwrap();
        let path = config.join("hud.jsonc");
        let background = assets.join("background.png");
        let source = LEGACY_TEMPLATE.replace(TEMPLATE_IMAGE, LEGACY_PERSONAL_IMAGE);
        fs::write(&path, &source).unwrap();
        let mut personal = FileState::open_personal(&dir.0).unwrap();
        let report = FileState::validate(&source).unwrap();
        let reference = Path::new(LEGACY_PERSONAL_IMAGE);
        assert!(personal.preview_png(&report, reference).is_err());
        fs::write(&background, b"different bytes").unwrap();
        assert!(matches!(
            personal.preview_png(&report, reference),
            Err(FileError::Conflict(_))
        ));
        assert!(personal.save(&source).is_err());
        assert_eq!(fs::read(&background).unwrap(), b"different bytes");
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        fs::write(&background, BACKGROUND).unwrap();
        assert_eq!(
            personal.preview_png(&report, reference).unwrap(),
            BACKGROUND
        );
        let mut selected = FileState::open_selected(&path).unwrap();
        assert!(matches!(
            selected.preview_png(&report, reference),
            Err(FileError::UnsafePath(_))
        ));
        assert!(matches!(
            selected.save(&source),
            Err(FileError::UnsafePath(_))
        ));
        let alternate = source.replace(LEGACY_PERSONAL_IMAGE, "../assets/./background.png");
        assert!(matches!(
            personal.save(&alternate),
            Err(FileError::UnsafePath(_))
        ));
        let new_asset = config.join(PERSONAL_IMAGE);
        fs::write(&new_asset, b"user asset").unwrap();
        assert!(matches!(
            personal.save(&source),
            Err(FileError::Conflict(_))
        ));
        assert_eq!(fs::read(&new_asset).unwrap(), b"user asset");
        fs::remove_file(&new_asset).unwrap();
        #[cfg(windows)]
        {
            let expected = source.replace(LEGACY_PERSONAL_IMAGE, PERSONAL_IMAGE);
            assert_eq!(personal.save(&source).unwrap(), expected);
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
            assert_eq!(fs::read(&new_asset).unwrap(), BACKGROUND);
            assert_eq!(fs::read(&background).unwrap(), BACKGROUND);
            assert!(matches!(
                personal.save(&source),
                Err(FileError::UnsafePath(_))
            ));
        }
    }

    #[test]
    fn existing_config_and_migrated_asset_are_never_clobbered() {
        let dir = TestDir::new();
        let mut state = FileState::open_personal(&dir.0).unwrap();
        let config = state.path();
        fs::create_dir(config.parent().unwrap()).unwrap();
        fs::write(&config, TEXT).unwrap();
        assert!(matches!(state.save(TEMPLATE), Err(FileError::Conflict(path)) if path == config));
        assert_eq!(fs::read_to_string(&config).unwrap(), TEXT);
        fs::remove_file(&config).unwrap();
        let asset = dir.0.join("config").join(PERSONAL_IMAGE);
        fs::write(&asset, b"already here").unwrap();
        let actual = state.save(LEGACY_TEMPLATE);
        assert!(matches!(&actual, Err(FileError::Conflict(path)) if *path == asset), "expected Conflict({asset:?}), got {actual:?}");
        assert_eq!(fs::read(&asset).unwrap(), b"already here");
        assert!(!config.exists());
    }

    #[test]
    fn personal_default_saves_without_touching_unreferenced_background() {
        let dir = TestDir::new();
        let mut state = FileState::open_personal(&dir.0).unwrap();
        let config = state.path();
        fs::create_dir(config.parent().unwrap()).unwrap();
        let asset = config.with_file_name(PERSONAL_IMAGE);
        fs::write(&asset, b"my own image").unwrap();
        assert_eq!(state.save(TEMPLATE).unwrap(), TEMPLATE);
        assert_eq!(fs::read(&asset).unwrap(), b"my own image");
        fs::remove_file(&config).unwrap();
        assert!(matches!(state.save(EDIT), Err(FileError::Conflict(p)) if p == config));
        assert!(!config.exists());
    }

    #[test]
    fn detects_external_edits_and_deletion() {
        let dir = TestDir::new();
        let path = dir.0.join("chosen.jsonc");
        fs::write(&path, TEXT).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        fs::write(&path, TEXT.replace("preserve", "external")).unwrap();
        assert!(matches!(state.save(EDIT), Err(FileError::Conflict(_))));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            TEXT.replace("preserve", "external")
        );
        fs::remove_file(&path).unwrap();
        assert!(matches!(state.save(EDIT), Err(FileError::Conflict(_))));
        assert!(!path.exists());
    }

    #[test]
    fn rejects_large_input_invalid_utf8_and_bad_schema() {
        let dir = TestDir::new();
        let path = dir.0.join("input.jsonc");
        let large = " ".repeat(MAX_CONFIG_BYTES + 1);
        fs::write(&path, &large).unwrap();
        assert!(matches!(
            FileState::open_selected(&path),
            Err(FileError::TooLarge)
        ));
        fs::write(&path, [0xff]).unwrap();
        assert!(matches!(
            FileState::open_selected(&path),
            Err(FileError::Utf8)
        ));
        fs::write(&path, TEXT).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        assert!(matches!(state.save(&large), Err(FileError::TooLarge)));
        assert!(matches!(state.save("{oops"), Err(FileError::Invalid(_))));
        assert!(matches!(
            state.save("{\"version\":1,\"nodes\":[{\"id\":\"oops\",\"type\":\"bad\"}]}"),
            Err(FileError::Invalid(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), TEXT);
    }

    #[test]
    fn collects_images_once_from_nested_fragment_definitions() {
        let source = r#"{
            "version": 1,
            "nodes": [
                {"id":"one","type":"fragment","ref":"outer"},
                {"id":"two","type":"fragment","ref":"outer"}
            ],
            "fragments": {
                "outer": [{"id":"nested","type":"fragment","ref":"inner"}],
                "inner": [{"id":"group","type":"group","children":[
                    {"id":"image","type":"image","path":"nested.png","width":10,"height":10}
                ]}],
                "unused": [{"id":"image","type":"image","path":"unused.png","width":10,"height":10}]
            }
        }"#;
        let report = FileState::validate(source).unwrap();
        let paths = images(&report).collect::<Vec<_>>();
        assert_eq!(paths, [Path::new("nested.png"), Path::new("unused.png")]);
    }

    #[test]
    fn rejects_out_of_scope_paths() {
        let dir = TestDir::new();
        let path = dir.0.join("input.jsonc");
        fs::write(&path, TEXT).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        let image = "{\"version\":1,\"nodes\":[{\"id\":\"bg\",\"type\":\"image\",\"path\":\"../background.png\",\"width\":10,\"height\":10}]}";
        assert!(matches!(state.save(image), Err(FileError::UnsafePath(_))));
        assert!(matches!(
            FileState::open_selected(&dir.0.join("image.png")),
            Err(FileError::UnsafePath(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), TEXT);
    }

    #[cfg(windows)]
    #[test]
    fn refuses_save_while_an_external_writer_holds_the_config() {
        let dir = TestDir::new();
        let path = dir.0.join("chosen.jsonc");
        fs::write(&path, TEXT).unwrap();
        let mut state = FileState::open_selected(&path).unwrap();
        let mut writer = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(matches!(state.save(EDIT), Err(FileError::Conflict(_))));
        writer.write_all(EDIT.as_bytes()).unwrap();
        assert!(matches!(state.save(EDIT), Err(FileError::Conflict(_))));
    }
}

#[cfg(windows)]
fn rename_windows(file: &File, destination: &Path, replace: bool) -> io::Result<()> {
    use std::ffi::c_void;
    use std::mem::offset_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct RenameInfo {
        flags: u32,
        root: *mut c_void,
        length: u32,
        name: [u16; 1],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            handle: *mut c_void,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
    }
    const FILE_RENAME_INFO_EX: i32 = 22;
    const REPLACE_EXISTING: u32 = 1;
    const POSIX_SEMANTICS: u32 = 2;

    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let name_bytes = name.len() * size_of::<u16>();
    let size =
        (offset_of!(RenameInfo, name) + name_bytes + size_of::<u16>()).max(size_of::<RenameInfo>());
    // Aligned, zero-initialized backing storage for the flexible filename member.
    let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<RenameInfo>();
    // SAFETY: The buffer is properly aligned and large enough for both the
    // fixed header and all UTF-16 units. The handle and buffer outlive the call.
    unsafe {
        (*info).flags = if replace {
            REPLACE_EXISTING | POSIX_SEMANTICS
        } else {
            0
        };
        (*info).length = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).name).cast(),
            name.len(),
        );
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FILE_RENAME_INFO_EX,
            info.cast(),
            size as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
