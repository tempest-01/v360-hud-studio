//! Self-contained scene state shared by the editor and CLI.
//!
//! The on-disk format is strict JSON: `{ "version": 1, "jsonc": "…",
//! "images": { "relative/name.png": "<hex PNG bytes>" } }`. The JSONC is
//! preserved verbatim. Resource keys use forward slashes and preserve case.

use crate::config::{self, Node, NodeKind};
use image::{ImageDecoder, Limits, codecs::png::PngDecoder};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeMap};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

pub const MAX_JSONC_BYTES: usize = config::MAX_CONFIG_BYTES;
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_VIDEO_BYTES: usize = 8 * 1024 * 1024;
const VERSION: u32 = 1;
// JSON escaping can expand control characters to six bytes and hex doubles PNG
// size. Allow for both the source and all referenced map keys plus punctuation.
const MAX_SNAPSHOT_BYTES: usize = 2 * (MAX_IMAGE_BYTES + MAX_VIDEO_BYTES) + 12 * MAX_JSONC_BYTES + 64 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedScene {
    jsonc: String,
    images: BTreeMap<String, Vec<u8>>,
    videos: BTreeMap<String, Vec<u8>>,
}

impl AppliedScene {
    /// Validate the entire scene and take ownership of its JSONC and PNG bytes.
    /// Resource keys must match the configuration after separator normalization.
    pub fn new(jsonc: String, images: BTreeMap<String, Vec<u8>>) -> io::Result<Self> {
        Self::new_with_media(jsonc, images, BTreeMap::new())
    }

    pub fn new_with_media(jsonc: String, images: BTreeMap<String, Vec<u8>>, videos: BTreeMap<String, Vec<u8>>) -> io::Result<Self> {
        let references = referenced_images(&jsonc)?;
        let video_references = referenced_videos(&jsonc)?;
        let mut normalized = BTreeMap::new();
        let mut total_bytes = 0;
        for (key, bytes) in images {
            add_image_bytes(&mut total_bytes, bytes.len())?;
            let key = image_key(&key)?;
            if !references.contains(&key) {
                return Err(invalid(format!("unreferenced PNG resource: {key}")));
            }
            if normalized.insert(key.clone(), bytes).is_some() {
                return Err(invalid(format!("duplicate PNG resource: {key}")));
            }
        }
        for key in references {
            let bytes = normalized.get(&key).ok_or_else(|| invalid(format!("missing PNG resource: {key}")))?;
            validate_png(bytes).map_err(|err| invalid(format!("invalid PNG resource {key}: {err}")))?;
        }
        let mut normalized_videos = BTreeMap::new();
        let mut video_bytes = 0usize;
        for (key, bytes) in videos {
            let key = media_key(&key)?;
            if bytes.len() > MAX_VIDEO_BYTES { return Err(invalid("MP4 resource exceeds 8 MiB")); }
            video_bytes = video_bytes.checked_add(bytes.len()).filter(|n| *n <= MAX_VIDEO_BYTES).ok_or_else(|| invalid("MP4 resources exceed 8 MiB"))?;
            if !video_references.contains(&key) { return Err(invalid(format!("unreferenced MP4 resource: {key}"))); }
            validate_mp4(&bytes)?;
            if normalized_videos.insert(key.clone(), bytes).is_some() { return Err(invalid(format!("duplicate MP4 resource: {key}"))); }
        }
        for key in video_references {
            if !normalized_videos.contains_key(&key) { return Err(invalid(format!("missing MP4 resource: {key}"))); }
        }
        Ok(Self { jsonc, images: normalized, videos: normalized_videos })
    }

    /// Display-only content identity shared by the paired CLI/editor; not a security checksum.
    pub fn revision(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.jsonc.hash(&mut h);
        self.images.hash(&mut h);
        self.videos.hash(&mut h);
        h.finish()
    }

    pub fn jsonc(&self) -> &str {
        &self.jsonc
    }

    pub fn images(&self) -> &BTreeMap<String, Vec<u8>> { &self.images }
    pub fn videos(&self) -> &BTreeMap<String, Vec<u8>> { &self.videos }
}

fn validate_mp4(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" { return Err(invalid("invalid MP4 resource")); }
    Ok(())
}

fn media_key(text: &str) -> io::Result<String> {
    if !text.to_ascii_lowercase().ends_with(".mp4") { return Err(invalid("video key must end in .mp4")); }
    // Reuse the Windows component validation while checking the MP4 extension separately.
    let surrogate = format!("{}.png", &text[..text.len() - 4]);
    image_key(&surrogate)?;
    Ok(text.replace('\\', "/"))
}

/// List the exact resource keys required to build the snapshot, without file IO.
/// This includes image nodes inside groups and all fragment definitions.
pub fn referenced_images(jsonc: &str) -> io::Result<BTreeSet<String>> {
    if jsonc.len() > MAX_JSONC_BYTES {
        return Err(invalid("scene JSONC exceeds 512 KiB"));
    }
    fn collect(nodes: &[Node], paths: &mut BTreeSet<String>) -> io::Result<()> {
        for node in nodes {
            match &node.kind {
                NodeKind::Image { path, .. } => {
                    let text = path.to_str().ok_or_else(|| invalid("non-UTF-8 image key"))?;
                    paths.insert(image_key(text)?);
                }
                NodeKind::Group { children } => collect(children, paths)?,
                // Fragment definitions are visited separately, including unused ones.
                _ => {}
            }
        }
        Ok(())
    }
    let report = config::parse_jsonc(jsonc).map_err(|err| invalid(err.to_string()))?;
    if let Some(err) = report.diagnostics.first() {
        return Err(invalid(err.to_string()));
    }
    let mut paths = BTreeSet::new();
    collect(report.config.background_media.as_slice(), &mut paths)?;
    collect(&report.config.nodes, &mut paths)?;
    for nodes in report.config.fragments.values() {
        collect(nodes, &mut paths)?;
    }
    Ok(paths)
}

pub fn referenced_videos(jsonc: &str) -> io::Result<BTreeSet<String>> {
    let report = config::parse_jsonc(jsonc).map_err(|e| invalid(e.to_string()))?;
    if let Some(error) = report.diagnostics.first() { return Err(invalid(error.to_string())); }
    fn collect(nodes: &[Node], paths: &mut BTreeSet<String>) -> io::Result<()> {
        for node in nodes {
            match &node.kind {
                NodeKind::Video { path, .. } => { paths.insert(media_key(path.to_str().ok_or_else(|| invalid("non-UTF8 MP4 key"))?)?); }
                NodeKind::Group { children } | NodeKind::Fragment { children, .. } => collect(children, paths)?,
                _ => {}
            }
        }
        Ok(())
    }
    let mut paths = BTreeSet::new();
    collect(report.config.background_media.as_slice(), &mut paths)?;
    collect(&report.config.nodes, &mut paths)?;
    for definition in report.config.fragments.values() { collect(definition, &mut paths)?; }
    Ok(paths)
}

fn image_key(text: &str) -> io::Result<String> {
    let valid_component = |part: &str| {
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return false;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        !device
    };
    if text.len() > 1024 || !text.split(['/', '\\']).all(valid_component) {
        return Err(invalid(format!("unsafe PNG resource key: {text:?}")));
    }
    let key = text.replace('\\', "/");
    if !Path::new(&key)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err(invalid(format!("resource key must end in .png: {key:?}")));
    }
    Ok(key)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn add_image_bytes(total: &mut usize, length: usize) -> io::Result<()> {
    *total = total
        .checked_add(length)
        .filter(|&n| n <= MAX_IMAGE_BYTES)
        .ok_or_else(|| invalid("scene PNG resources exceed 64 MiB"))?;
    Ok(())
}

fn validate_png(bytes: &[u8]) -> io::Result<()> {
    let mut chunks = bytes
        .strip_prefix(PNG_SIGNATURE)
        .ok_or_else(|| invalid("missing PNG signature"))?;
    // PngDecoder decodes the image data but can stop before the final chunk.
    // Validate complete framing and checksums, including IEND and ancillary chunks.
    loop {
        let size = chunks
            .first_chunk::<4>()
            .copied()
            .map(u32::from_be_bytes)
            .ok_or_else(|| invalid("missing PNG IEND"))?;
        let end = (size as usize)
            .checked_add(8)
            .filter(|end| *end <= chunks.len().saturating_sub(4))
            .ok_or_else(|| invalid("truncated PNG chunk"))?;
        let kind = &chunks[4..8];
        let checksum = u32::from_be_bytes(chunks[end..end + 4].try_into().unwrap());
        if png_crc32(&chunks[4..end]) != checksum {
            return Err(invalid("incorrect PNG chunk checksum"));
        }
        if matches!(kind, b"acTL" | b"fcTL" | b"fdAT") {
            return Err(invalid("animated PNG is unsupported"));
        }
        chunks = &chunks[end + 4..];
        if kind == b"IEND" {
            if size != 0 || !chunks.is_empty() {
                return Err(invalid("invalid PNG IEND"));
            }
            break;
        }
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(MAX_IMAGE_BYTES as u64);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits)
        .map_err(|error| invalid(error.to_string()))?;
    let (width, height) = decoder.dimensions();
    let decoded_bytes = decoder.total_bytes();
    if u64::from(width) * u64::from(height) > 8 * 1024 * 1024
        || decoded_bytes > MAX_IMAGE_BYTES as u64
    {
        return Err(invalid("PNG exceeds renderer's pixel or decode limit"));
    }
    decoder
        .read_image(&mut vec![0; decoded_bytes as usize])
        .map_err(|error| invalid(error.to_string()))
}

fn png_crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut entry = 0;
        while entry < 256 {
            let mut crc = entry as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 == 0 {
                    crc >> 1
                } else {
                    (crc >> 1) ^ 0xedb8_8320
                };
                bit += 1;
            }
            table[entry] = crc;
            entry += 1;
        }
        table
    };
    !bytes.iter().fold(!0, |crc, &byte| {
        (crc >> 8) ^ TABLE[((crc as u8) ^ byte) as usize]
    })
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u32,
    jsonc: &'a str,
    #[serde(serialize_with = "write_images")]
    images: &'a BTreeMap<String, Vec<u8>>,
    #[serde(serialize_with = "write_videos")]
    videos: &'a BTreeMap<String, Vec<u8>>,
}

fn write_images<S: Serializer>(
    images: &BTreeMap<String, Vec<u8>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(images.len()))?;
    const HEX: &[u8] = b"0123456789abcdef";
    for (key, bytes) in images {
        let mut text = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 15) as usize] as char);
        }
        map.serialize_entry(key, &text)?;
    }
    map.end()
}

fn write_videos<S: Serializer>(videos: &BTreeMap<String, Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(videos.len()))?;
    const HEX: &[u8] = b"0123456789abcdef";
    for (key, bytes) in videos {
        let mut text = String::with_capacity(bytes.len() * 2);
        for &byte in bytes { text.push(HEX[(byte >> 4) as usize] as char); text.push(HEX[(byte & 15) as usize] as char); }
        map.serialize_entry(key, &text)?;
    }
    map.end()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u32,
    jsonc: String,
    #[serde(deserialize_with = "read_images")]
    images: BTreeMap<String, Vec<u8>>,
    #[serde(default, deserialize_with = "read_videos")]
    videos: BTreeMap<String, Vec<u8>>,
}

fn read_videos<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, Vec<u8>>, D::Error> {
    let encoded: BTreeMap<String, String> = BTreeMap::deserialize(deserializer)?;
    let mut total = 0usize; let mut result = BTreeMap::new();
    for (key, text) in encoded {
        if !key.to_ascii_lowercase().ends_with(".mp4") { return Err(de::Error::custom("video key must end with .mp4")); }
        if text.len() % 2 != 0 || text.len() / 2 > MAX_VIDEO_BYTES { return Err(de::Error::custom("invalid or oversized MP4 hex")); }
        total = total.checked_add(text.len() / 2).filter(|n| *n <= MAX_VIDEO_BYTES).ok_or_else(|| de::Error::custom("MP4 resources exceed 8 MiB"))?;
        let mut bytes = Vec::with_capacity(text.len() / 2);
        for pair in text.as_bytes().chunks_exact(2) {
            let nib = |b: u8| match b { b'0'..=b'9' => Some(b-b'0'), b'a'..=b'f' => Some(b-b'a'+10), _ => None };
            bytes.push((nib(pair[0]).ok_or_else(|| de::Error::custom("invalid MP4 hex"))? << 4) | nib(pair[1]).ok_or_else(|| de::Error::custom("invalid MP4 hex"))?);
        }
        validate_mp4(&bytes).map_err(de::Error::custom)?; result.insert(key, bytes);
    }
    Ok(result)
}

fn read_images<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Vec<u8>>, D::Error> {
    struct Images;
    impl<'de> de::Visitor<'de> for Images {
        type Value = BTreeMap<String, Vec<u8>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object mapping relative PNG names to lowercase hex strings")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            fn nibble(byte: u8) -> Option<u8> {
                match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    _ => None,
                }
            }
            let mut images = BTreeMap::new();
            let mut total_bytes = 0;
            while let Some(key) = map.next_key::<String>()? {
                if image_key(&key).map_err(de::Error::custom)? != key {
                    return Err(de::Error::custom("PNG key must use forward slashes"));
                }
                if images.contains_key(&key) {
                    return Err(de::Error::custom("duplicate PNG resource key"));
                }
                let text: String = map.next_value()?;
                if text.len() % 2 != 0 {
                    return Err(de::Error::custom("invalid PNG hex length"));
                }
                add_image_bytes(&mut total_bytes, text.len() / 2).map_err(de::Error::custom)?;
                let mut bytes = Vec::with_capacity(text.len() / 2);
                for pair in text.as_bytes().chunks_exact(2) {
                    let high =
                        nibble(pair[0]).ok_or_else(|| de::Error::custom("invalid PNG hex"))?;
                    let low =
                        nibble(pair[1]).ok_or_else(|| de::Error::custom("invalid PNG hex"))?;
                    bytes.push((high << 4) | low);
                }
                images.insert(key, bytes);
            }
            Ok(images)
        }
    }
    deserializer.deserialize_map(Images)
}

fn decode_snapshot(bytes: &[u8]) -> io::Result<AppliedScene> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(invalid("snapshot file exceeds its size limit"));
    }
    let snapshot: Snapshot =
        serde_json::from_slice(bytes).map_err(|err| invalid(err.to_string()))?;
    if snapshot.version != VERSION {
        return Err(invalid(format!(
            "unsupported snapshot version {}",
            snapshot.version
        )));
    }
    AppliedScene::new_with_media(snapshot.jsonc, snapshot.images, snapshot.videos)
}

/// Only this fixed path beneath the caller's trusted absolute root is used.
pub fn applied_scene_path(root: &Path) -> PathBuf {
    root.join("config").join("applied-scene.json")
}

/// Read the fixed, guarded snapshot bytes without decoding PNGs.
/// `None` means the snapshot file is absent.
pub fn read_applied_scene_bytes(root: &Path) -> io::Result<Option<Vec<u8>>> {
    platform::read_bytes(root)
}

pub enum SnapshotRead {
    Missing,
    Unchanged,
    Changed(Vec<u8>),
}

/// Compare against the exact previous bytes under the existing file guard.
/// An unchanged snapshot does not require allocating a second full buffer.
pub fn read_applied_scene_update(root: &Path, previous: Option<&[u8]>) -> io::Result<SnapshotRead> {
    platform::read_update(root, previous)
}

/// Decode and revalidate a previously read snapshot byte sequence.
pub fn decode_applied_scene_bytes(bytes: &[u8]) -> io::Result<AppliedScene> {
    decode_snapshot(bytes)
}

/// Load and revalidate the fixed state file. A missing file returns NotFound.
pub fn load_applied_scene(root: &Path) -> io::Result<AppliedScene> {
    let bytes = read_applied_scene_bytes(root)?.ok_or_else(|| io::ErrorKind::NotFound)?;
    decode_applied_scene_bytes(&bytes)
}

/// Atomically create the file if `expected` is None, or replace the exact
/// validated snapshot in `expected`. Changed or concurrently locked state
/// returns AlreadyExists. Missing expected state returns NotFound. Corrupt
/// state returns InvalidData and is preserved. Unsupported IO fails closed.
pub fn save_applied_scene(
    root: &Path,
    expected: Option<&AppliedScene>,
    scene: &AppliedScene,
) -> io::Result<()> {
    platform::save(root, expected, scene)
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(super) fn read_bytes(_root: &Path) -> io::Result<Option<Vec<u8>>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "safe snapshot IO requires Windows"))
    }

    pub(super) fn read_update(_root: &Path, _previous: Option<&[u8]>) -> io::Result<SnapshotRead> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "safe snapshot IO requires Windows"))
    }

    pub(super) fn save(
        _root: &Path,
        _expected: Option<&AppliedScene>,
        _scene: &AppliedScene,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic snapshot save requires Windows TxF",
        ))
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{BufWriter, Read, Write};
    use std::os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};

    const READ: u32 = 0x8000_0000;
    const WRITE: u32 = 0x4000_0000;
    const DELETE: u32 = 0x0001_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const CREATE_NEW: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    const SHARE_ALL: u32 = 7;
    static STAGE_ID: AtomicU64 = AtomicU64::new(0);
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
            tx: Handle,
            version: Handle,
            extended: Handle,
        ) -> Handle;
        fn DeleteFileTransactedW(name: *const u16, tx: Handle) -> i32;
        fn MoveFileTransactedW(
            from: *const u16,
            to: *const u16,
            progress: Handle,
            data: Handle,
            flags: u32,
            tx: Handle,
        ) -> i32;
    }

    fn result_error() -> io::Error {
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(32 | 33 | 6800)) {
            conflict()
        } else {
            error
        }
    }

    fn conflict() -> io::Error {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "applied scene changed or is locked",
        )
    }

    fn checked_handle(handle: Handle) -> io::Result<OwnedHandle> {
        if handle as isize == -1 || handle.is_null() {
            return Err(result_error());
        }
        // SAFETY: the successful Win32 calls above return an owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut text: Vec<u16> = path.as_os_str().encode_wide().collect();
        if text.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL in snapshot root",
            ));
        }
        text.push(0);
        Ok(text)
    }

    fn is_reparse(metadata: &Metadata) -> bool {
        metadata.file_attributes() & 0x400 != 0
    }

    fn directory(path: &Path) -> io::Result<File> {
        let handle = OpenOptions::new()
            .access_mode(0x80)
            .share_mode(3)
            .custom_flags(OPEN_REPARSE_POINT | 0x0200_0000)
            .open(path)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || is_reparse(&meta) {
            return Err(invalid(format!(
                "unsafe snapshot directory: {}",
                path.display()
            )));
        }
        Ok(handle)
    }

    fn lock_scope(root: &Path, create: bool) -> io::Result<Vec<File>> {
        if !root.is_absolute()
            || root
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snapshot root must be a trusted absolute path",
            ));
        }
        // Omit FILE_SHARE_DELETE on every ancestor so none can be replaced
        // while the fixed child is opened, read or published.
        let ancestors: Vec<_> = root.ancestors().collect();
        let mut scope: Vec<File> = ancestors
            .into_iter()
            .rev()
            .map(directory)
            .collect::<io::Result<_>>()?;
        let config = root.join("config");
        let config_handle = match directory(&config) {
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&config) {
                    Ok(()) => (),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(err) => return Err(err),
                }
                directory(&config)?
            }
            result => result?,
        };
        scope.push(config_handle);
        Ok(scope)
    }

    fn snapshot_length(file: &File) -> io::Result<usize> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_reparse(&metadata) {
            return Err(invalid(
                "snapshot must be a regular file without reparse data",
            ));
        }
        if metadata.len() > MAX_SNAPSHOT_BYTES as u64 {
            return Err(invalid("snapshot file exceeds its size limit"));
        }
        Ok(metadata.len() as usize)
    }

    fn finish_snapshot(mut input: impl Read, mut bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        if bytes.len() <= MAX_SNAPSHOT_BYTES {
            input.by_ref().take((MAX_SNAPSHOT_BYTES - bytes.len()) as u64 + 1)
                .read_to_end(&mut bytes)?;
        }
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(invalid("snapshot file exceeds its size limit"));
        }
        Ok(bytes)
    }

    /// Bounded read from an already opened, guarded snapshot handle.
    fn snapshot_bytes(file: &File) -> io::Result<Vec<u8>> {
        snapshot_length(file)?;
        finish_snapshot(file, Vec::new())
    }

    fn compare_snapshot(mut input: impl Read, len: usize, previous: Option<&[u8]>) -> io::Result<SnapshotRead> {
        let Some(previous) = previous.filter(|old| old.len() == len) else {
            return finish_snapshot(input, Vec::new()).map(SnapshotRead::Changed);
        };
        let mut block = [0u8; 128 * 1024];
        let mut matched = 0;
        loop {
            // Probe EOF even after the full expected prefix matched. A short
            // read is not EOF; a later read may still return more bytes.
            let want = (len - matched).clamp(1, block.len());
            let count = match input.read(&mut block[..want]) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                outcome => outcome?,
            };
            if count == 0 {
                return if matched == len {
                    Ok(SnapshotRead::Unchanged)
                } else {
                    Ok(SnapshotRead::Changed(previous[..matched].to_vec()))
                };
            }
            if matched == len || block[..count] != previous[matched..matched + count] {
                // The prefix is byte-for-byte equal; copy it only on change
                // and keep reading from the same handle after this block.
                let mut bytes = Vec::with_capacity(len);
                bytes.extend_from_slice(&previous[..matched]);
                bytes.extend_from_slice(&block[..count]);
                return finish_snapshot(input, bytes).map(SnapshotRead::Changed);
            }
            matched += count;
        }
    }

    #[cfg(test)]
    #[test]
    fn comparison_preserves_exact_bytes_across_short_reads_and_same_size_rewrites() {
        struct ShortReads<'a>(&'a [u8]);
        impl Read for ShortReads<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let count = buf.len().min(7919);
                self.0.read(&mut buf[..count])
            }
        }
        let original: Vec<u8> = (0..500_000).map(|i| (i % 191) as u8).collect();
        let check = |input: &[u8]| compare_snapshot(
            ShortReads(input), original.len(), Some(&original)
        ).unwrap();
        assert!(matches!(check(&original), SnapshotRead::Unchanged));
        let mut changed = original.clone();
        changed[370_019] ^= 1;
        assert!(matches!(check(&changed), SnapshotRead::Changed(v) if v == changed));
        let shorter = &original[..490_000];
        assert!(matches!(check(shorter), SnapshotRead::Changed(v) if v == shorter));
        let mut longer = original.clone();
        longer.push(1);
        assert!(matches!(check(&longer), SnapshotRead::Changed(v) if v == longer));
    }

    fn read_snapshot(file: &File) -> io::Result<AppliedScene> {
        decode_snapshot(&snapshot_bytes(file)?)
    }

    pub(super) fn read_bytes(root: &Path) -> io::Result<Option<Vec<u8>>> {
        with_snapshot_file(root, snapshot_bytes)
    }

    pub(super) fn read_update(root: &Path, previous: Option<&[u8]>) -> io::Result<SnapshotRead> {
        Ok(with_snapshot_file(root, |file| {
            compare_snapshot(file, snapshot_length(file)?, previous)
        })?.unwrap_or(SnapshotRead::Missing))
    }

    fn with_snapshot_file<T>(root: &Path, read: impl FnOnce(&File) -> io::Result<T>) -> io::Result<Option<T>> {
        let _scope = match lock_scope(root, false) {
            Ok(scope) => scope,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let path = applied_scene_path(root);
        let file = match OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        read(&file).map(Some)
    }

    fn open_transacted(
        path: &[u16],
        access: u32,
        disposition: u32,
        tx: Handle,
    ) -> io::Result<File> {
        // SAFETY: the path is nul-terminated, tx is live, and unused pointers are null.
        let handle = checked_handle(unsafe {
            CreateFileTransactedW(
                path.as_ptr(),
                access,
                SHARE_ALL,
                null_mut(),
                disposition,
                OPEN_REPARSE_POINT,
                null_mut(),
                tx,
                null_mut(),
                null_mut(),
            )
        })?;
        Ok(File::from(handle))
    }

    pub(super) fn save(
        root: &Path,
        expected: Option<&AppliedScene>,
        scene: &AppliedScene,
    ) -> io::Result<()> {
        let _scope = lock_scope(root, expected.is_none())?;
        let path = applied_scene_path(root);
        let destination = wide(&path)?;
        // A transaction with no successful commit rolls back when its handles close.
        // SAFETY: optional pointers are null and all other parameters are defaults.
        let transaction = checked_handle(unsafe {
            CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 0, null())
        })?;
        let tx = transaction.as_raw_handle();
        // DELETE enlists the existing file in the transaction before validation,
        // excluding concurrent writers until the compare-and-replace commits.
        let previous = match open_transacted(&destination, READ | DELETE, OPEN_EXISTING, tx) {
            Ok(file) => {
                let actual = read_snapshot(&file)?;
                if expected != Some(&actual) {
                    return Err(conflict());
                }
                Some(file)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => None,
            Err(error) => return Err(error),
        };
        let id = STAGE_ID.fetch_add(1, Ordering::Relaxed);
        let stage_path =
            path.with_file_name(format!(".applied-scene-{}-{id}.tmp", std::process::id()));
        let stage = wide(&stage_path)?;
        let mut output = BufWriter::new(open_transacted(&stage, WRITE, CREATE_NEW, tx)?);
        let wire = SnapshotRef {
            version: VERSION,
            jsonc: &scene.jsonc,
            images: &scene.images,
            videos: &scene.videos,
        };
        serde_json::to_writer(&mut output, &wire).map_err(io::Error::other)?;
        output.flush()?;
        output.get_ref().sync_all()?;
        drop(output);
        // SAFETY: both paths are nul-terminated and the transaction remains live.
        if previous.is_some() && unsafe { DeleteFileTransactedW(destination.as_ptr(), tx) } == 0 {
            return Err(result_error());
        }
        drop(previous);
        // No replace flag: an unexpected new destination aborts the transaction.
        if unsafe {
            MoveFileTransactedW(
                stage.as_ptr(),
                destination.as_ptr(),
                null_mut(),
                null_mut(),
                0,
                tx,
            )
        } == 0
        {
            return Err(result_error());
        }
        if unsafe { CommitTransaction(tx) } == 0 {
            return Err(result_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    const EMPTY: &str = "{\"version\":1,\"nodes\":[]}";
    const WITH_IMAGE: &str = r#"{
        // preserve JSONC exactly
        "version": 1,
        "nodes": [{"id":"img","type":"image","path":"images/pixel.PNG","width":1,"height":1}],
    }"#;
    const KEY: &str = "images/pixel.PNG";

    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[12, 34, 56, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn scene(bytes: Vec<u8>) -> io::Result<AppliedScene> {
        AppliedScene::new(
            WITH_IMAGE.to_owned(),
            BTreeMap::from([(KEY.to_owned(), bytes)]),
        )
    }

    fn encode(scene: &AppliedScene) -> Vec<u8> {
        serde_json::to_vec(&SnapshotRef {
            version: VERSION,
            jsonc: scene.jsonc(),
            images: scene.images(),
            videos: scene.videos(),
        })
        .unwrap()
    }

    #[test]
    fn s5_video_snapshot_is_bounded_referenced_and_old_snapshots_still_load() {
        let jsonc = r#"{"version":1,"nodes":[{"id":"v","type":"video","path":"clip.mp4","width":20,"height":20}]}"#;
        let mut mp4 = vec![0u8; 20]; mp4[4..8].copy_from_slice(b"ftyp");
        let scene = AppliedScene::new_with_media(jsonc.to_owned(), BTreeMap::new(), BTreeMap::from([("clip.mp4".into(), mp4.clone())])).unwrap();
        let loaded = decode_snapshot(&encode(&scene)).unwrap();
        assert_eq!(loaded.videos().get("clip.mp4"), Some(&mp4));
        assert!(AppliedScene::new_with_media(jsonc.to_owned(), BTreeMap::new(), BTreeMap::new()).is_err());
        assert!(AppliedScene::new_with_media(jsonc.to_owned(), BTreeMap::new(), BTreeMap::from([("other.mp4".into(), mp4.clone())])).is_err());
        assert!(AppliedScene::new_with_media(jsonc.to_owned(), BTreeMap::new(), BTreeMap::from([("clip.mp4".into(), vec![0; MAX_VIDEO_BYTES + 1])])).is_err());
        let old = format!("{{\"version\":1,\"jsonc\":{},\"images\":{{}}}}", serde_json::to_string(EMPTY).unwrap());
        assert!(decode_snapshot(old.as_bytes()).unwrap().videos().is_empty());
    }

    #[test]
    fn roundtrip_wire_preserves_jsonc_and_png_bytes() {
        let scene = scene(png()).unwrap();
        let wire = encode(&scene);
        let json: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["jsonc"], WITH_IMAGE);
        assert!(
            json["images"][KEY]
                .as_str()
                .unwrap()
                .starts_with("89504e470d0a1a0a")
        );
        assert_eq!(decode_snapshot(&wire).unwrap(), scene);
    }

    #[test]
    fn size_limits() {
        let mut jsonc = EMPTY.to_owned();
        jsonc.extend(std::iter::repeat_n(' ', MAX_JSONC_BYTES - EMPTY.len()));
        assert!(AppliedScene::new(jsonc.clone(), BTreeMap::new()).is_ok());
        jsonc.push(' ');
        assert!(AppliedScene::new(jsonc, BTreeMap::new()).is_err());
        assert!(
            scene(vec![0; MAX_IMAGE_BYTES + 1])
                .unwrap_err()
                .to_string()
                .contains("64 MiB")
        );
        let mut total = MAX_IMAGE_BYTES - 2;
        assert!(add_image_bytes(&mut total, 2).is_ok());
        assert!(add_image_bytes(&mut total, 1).is_err());
    }

    #[test]
    fn rejects_absolute_parent_and_unsafe_png_keys() {
        for path in [
            "../pixel.png",
            "images/../pixel.png",
            "images\\..\\pixel.png",
            "/pixel.png",
            "C:/pixel.png",
            "C:pixel.png",
            "//server/share/pixel.png",
            "images//pixel.png",
            "images/./pixel.png",
            "images/pixel.png:stream",
            "NUL.png",
            "x/LPT².png",
            "pixel.jpg",
        ] {
            assert!(image_key(path).is_err(), "unexpectedly accepted {path:?}");
            let config =
                WITH_IMAGE.replace(KEY, serde_json::to_string(path).unwrap().trim_matches('"'));
            assert!(
                referenced_images(&config).is_err(),
                "unexpectedly accepted {path:?}"
            );
        }
        assert_eq!(image_key("images\\pixel.PNG").unwrap(), KEY);
    }

    #[test]
    fn rejects_invalid_signature_and_corrupt_png() {
        assert!(
            scene(b"not a PNG".to_vec())
                .unwrap_err()
                .to_string()
                .contains("signature")
        );
        assert!(scene(PNG_SIGNATURE.to_vec()).is_err());
        let mut bytes = png();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert!(scene(bytes).unwrap_err().to_string().contains("checksum"));
        let mut bytes = png();
        let idat = bytes.windows(4).position(|chunk| chunk == b"IDAT").unwrap();
        let len = u32::from_be_bytes(bytes[idat - 4..idat].try_into().unwrap()) as usize;
        bytes[idat + 4] = 0;
        let end = idat + 4 + len;
        let checksum = png_crc32(&bytes[idat..end]).to_be_bytes();
        bytes[end..end + 4].copy_from_slice(&checksum);
        assert!(
            scene(bytes).is_err(),
            "checksum alone does not validate compression"
        );
    }

    #[test]
    fn rejects_missing_extra_duplicate_and_invalid_version() {
        assert!(
            AppliedScene::new(WITH_IMAGE.to_owned(), BTreeMap::new())
                .unwrap_err()
                .to_string()
                .contains("missing PNG")
        );
        assert!(
            AppliedScene::new(EMPTY.to_owned(), BTreeMap::from([(KEY.to_owned(), png())])).is_err()
        );
        let scene = scene(png()).unwrap();
        let mut data: serde_json::Value = serde_json::from_slice(&encode(&scene)).unwrap();
        data["version"] = 99.into();
        assert!(decode_snapshot(&serde_json::to_vec(&data).unwrap()).is_err());
        assert!(
            decode_snapshot(br#"{"version":1,"jsonc":"","images":{"img.png":"","img.png":"00"}}"#)
                .is_err()
        );
    }

    #[cfg(windows)]
    mod windows {
        use super::*;
        use std::{
            fs,
            sync::atomic::{AtomicU64, Ordering},
        };

        struct TestRoot(PathBuf);
        impl TestRoot {
            fn new() -> Self {
                static ID: AtomicU64 = AtomicU64::new(0);
                loop {
                    let id = ID.fetch_add(1, Ordering::Relaxed);
                    let path = std::env::temp_dir()
                        .join(format!("valkyrie-applied-test-{}-{id}", std::process::id()));
                    match fs::create_dir(&path) {
                        Ok(()) => return Self(path.canonicalize().unwrap()),
                        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                        Err(err) => panic!("cannot create test root: {err}"),
                    }
                }
            }
        }

        impl Drop for TestRoot {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn atomic_roundtrip_and_stale_conflict() {
            let root = TestRoot::new();
            let first = scene(png()).unwrap();
            let second = AppliedScene::new(EMPTY.to_owned(), BTreeMap::new()).unwrap();
            save_applied_scene(&root.0, None, &first).unwrap();
            assert_eq!(load_applied_scene(&root.0).unwrap(), first);
            assert_eq!(
                save_applied_scene(&root.0, None, &second)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
            save_applied_scene(&root.0, Some(&first), &second).unwrap();
            let before = fs::read(applied_scene_path(&root.0)).unwrap();
            assert_eq!(
                save_applied_scene(&root.0, Some(&first), &first)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(fs::read(applied_scene_path(&root.0)).unwrap(), before);
            assert_eq!(load_applied_scene(&root.0).unwrap(), second);
            assert_eq!(fs::read_dir(root.0.join("config")).unwrap().count(), 1);
        }

        #[test]
        fn atomic_missing_corrupt_and_oversized_snapshot_fail_closed() {
            let root = TestRoot::new();
            let scene = scene(png()).unwrap();
            let path = applied_scene_path(&root.0);
            assert_eq!(
                load_applied_scene(&root.0).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
            assert_eq!(
                save_applied_scene(&root.0, Some(&scene), &scene)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotFound
            );
            assert!(!path.exists());
            fs::create_dir(root.0.join("config")).unwrap();
            assert_eq!(
                save_applied_scene(&root.0, Some(&scene), &scene)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotFound
            );
            for corrupt in [
                &b"not json"[..],
                br#"{"version":77,"jsonc":"","images":{}}"#,
            ] {
                fs::write(&path, corrupt).unwrap();
                assert_eq!(
                    load_applied_scene(&root.0).unwrap_err().kind(),
                    io::ErrorKind::InvalidData
                );
                for expected in [None, Some(&scene)] {
                    assert_eq!(
                        save_applied_scene(&root.0, expected, &scene)
                            .unwrap_err()
                            .kind(),
                        io::ErrorKind::InvalidData
                    );
                    assert_eq!(fs::read(&path).unwrap(), corrupt);
                }
            }
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(MAX_SNAPSHOT_BYTES as u64 + 1)
                .unwrap();
            assert_eq!(
                load_applied_scene(&root.0).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                fs::metadata(&path).unwrap().len(),
                MAX_SNAPSHOT_BYTES as u64 + 1
            );
        }
    }
}
