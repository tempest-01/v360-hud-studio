//! Poll and compile HUD configurations without disturbing the active renderer on failure.

use std::collections::{BTreeMap, hash_map::DefaultHasher};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{self, MAX_CONFIG_BYTES};
use crate::config_render::ConfigRenderer;

const DEFAULT_CONFIG: &str = "assets/templates/default.jsonc";
const USER_CONFIG: &str = "config/hud.jsonc";
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;

/// Hardware streaming and device-free rendering share the applied-scene selection.
pub struct SceneReload {
    snapshot: Option<AppliedReload>,
    fallback: Option<ConfigReload>,
}

impl SceneReload {
    pub fn new(explicit_path: Option<PathBuf>) -> io::Result<Self> {
        Self::with_policy(explicit_path, false)
    }

    pub fn applied_only() -> io::Result<Self> {
        Self::with_policy(None, true)
    }

    fn with_policy(explicit_path: Option<PathBuf>, applied_only: bool) -> io::Result<Self> {
        // An explicit CLI --config is a developer override with live file reload.
        if let Some(path) = explicit_path {
            return Ok(Self { snapshot: None, fallback: Some(ConfigReload::new(path)?) });
        }
        let root = crate::project_root::resource_root();
        Self::from_root(root, applied_only)
    }

    fn from_root(root: PathBuf, applied_only: bool) -> io::Result<Self> {
        let mut snapshot = AppliedReload {
            path: crate::applied_scene::applied_scene_path(&root),
            root,
            active: None,
            last_warning: None,
            attempted_revision: None,
            observed: None,
            observed_ffmpeg: None,
            pending: None,
            #[cfg(test)]
            decodes: 0,
            next_poll: Instant::now(),
        };
        snapshot.poll_resolving(Instant::now(), config::ffmpeg_path_in, false);
        let fallback = if snapshot.active.is_some() {
            None
        } else if applied_only {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no valid applied scene; refusing automatic stream"));
        } else {
            // Never select or watch a draft. With no applied snapshot, compile the
            // bundled default once; only an explicit Apply may replace it.
            let bundled = snapshot.root.join(DEFAULT_CONFIG);
            Some(ConfigReload::from_candidates(vec![Candidate::new(bundled, false)]))
        };
        Ok(Self { snapshot: Some(snapshot), fallback })
    }

    pub fn renderer(&self) -> Option<&ConfigRenderer> {
        self.active_scene()
            .map(|scene| &scene.renderer)
            .or_else(|| self.fallback.as_ref().and_then(ConfigReload::renderer))
    }

    pub fn scene_identity(&self) -> Option<(u64, &str)> {
        let snapshot = self.snapshot.as_ref()?;
        let scene = snapshot.active.as_ref()?;
        // The snapshot format has no scene-name field. Use its filename.
        Some((scene.hash, snapshot.path.file_stem()?.to_str()?))
    }

    /// Constant-time status of the last renderer actually selected for a frame.
    pub fn output_identity(&self) -> String {
        if let Some(active) = self.active_scene() { return format!("{:016x}", active.hash); }
        match self.fallback.as_ref().and_then(ConfigReload::active_path) {
            Some(path) if path.ends_with(DEFAULT_CONFIG) => "default".into(),
            Some(path) if path.ends_with(USER_CONFIG) => "personal".into(),
            Some(_) => "explicit".into(), None => "unknown".into(),
        }
    }

    pub fn rejected_revision(&self) -> Option<&str> {
        let state = self.snapshot.as_ref()?;
        state.last_warning.as_ref()?;
        Some(state.attempted_revision.as_deref().unwrap_or("unknown"))
    }

    /// True when a different renderer was successfully installed, not on rejection.
    pub fn poll(&mut self) -> bool {
        if let Some(snapshot) = self.snapshot.as_mut() {
            let changed = snapshot.poll(Instant::now());
            if snapshot.active.is_some() {
                self.fallback = None;
            }
            changed
        } else {
            // Only explicit CLI --config follows loose files.
            self.fallback.as_mut().is_some_and(ConfigReload::poll)
        }
    }

    fn active_scene(&self) -> Option<&ActiveScene> {
        self.snapshot.as_ref()?.active.as_ref()
    }
}

struct AppliedReload {
    root: PathBuf,
    path: PathBuf,
    active: Option<ActiveScene>,
    last_warning: Option<String>,
    attempted_revision: Option<String>,
    observed: Option<Vec<u8>>,
    observed_ffmpeg: Option<Result<PathBuf, String>>,
    pending: Option<std::sync::mpsc::Receiver<io::Result<Option<ActiveScene>>>>,
    #[cfg(test)]
    decodes: usize,
    next_poll: Instant,
}

struct ActiveScene {
    hash: u64,
    decoder: Option<Result<PathBuf, String>>,
    renderer: ConfigRenderer,
}

impl AppliedReload {
    fn poll(&mut self, now: Instant) -> bool {
        self.poll_resolving(now, config::ffmpeg_path_in, true)
    }

    #[cfg(test)]
    fn poll_with_decoder(&mut self, now: Instant, resolve: impl Fn(&Path) -> Result<PathBuf, String>) -> bool {
        self.poll_resolving(now, resolve, false)
    }

    fn poll_resolving(
        &mut self,
        now: Instant,
        resolve: impl Fn(&Path) -> Result<PathBuf, String>,
        allow_background: bool,
    ) -> bool {
        if now < self.next_poll {
            return false;
        }
        self.next_poll = now + POLL_INTERVAL;
        use crate::applied_scene::SnapshotRead;
        let read = crate::applied_scene::read_applied_scene_update(&self.root, self.observed.as_deref());
        if read.is_err() {
            // A transient IO failure must not leave a permanent warning if exactly
            // the same valid bytes become readable on the following poll.
            self.attempted_revision = None;
            self.observed = None;
            self.observed_ffmpeg = None;
            self.pending = None;
        }
        let result = read.and_then(|update| {
            let decoder = match update {
                SnapshotRead::Missing if self.observed.is_none() => return Ok(None),
                SnapshotRead::Missing => {
                    self.observed = None;
                    self.observed_ffmpeg = None;
                    self.attempted_revision = None;
                    self.pending = None;
                    return if self.active.is_some() {
                        Err(io::Error::new(io::ErrorKind::NotFound, "applied scene snapshot disappeared"))
                    } else {
                        Ok(None)
                    };
                }
                SnapshotRead::Unchanged => {
                    // Byte equality is not enough if the decoder choice changed.
                    let decoder = self.observed_ffmpeg.as_ref().map(|_| resolve(&self.root));
                    if decoder == self.observed_ffmpeg {
                        use std::sync::mpsc::TryRecvError;
                        let Some(pending) = self.pending.as_ref() else { return Ok(None); };
                        return match pending.try_recv() {
                            Ok(result) => { self.pending = None; result }
                            Err(TryRecvError::Empty) => Ok(None),
                            Err(TryRecvError::Disconnected) => {
                                self.pending = None;
                                Err(io::Error::other("video scene validation stopped unexpectedly"))
                            }
                        };
                    }
                    decoder
                }
                SnapshotRead::Changed(bytes) => {
                    self.observed = Some(bytes);
                    None
                }
            };
            self.observed_ffmpeg = None;
            self.attempted_revision = None;
            // A newer snapshot or updated external configuration wins; any
            // older completed decode is prevented from replacing the screen.
            self.pending = None;
            #[cfg(test)]
            { self.decodes += 1; }
            let bytes = self.observed.as_deref().expect("snapshot bytes already loaded");
            let scene = crate::applied_scene::decode_applied_scene_bytes(bytes)?;
            let hash = scene.revision();
            self.attempted_revision = Some(format!("{hash:016x}"));
            if !scene.videos().is_empty() {
                self.observed_ffmpeg = decoder.or_else(|| Some(resolve(&self.root)));
            }
            let decoder = self.observed_ffmpeg.clone();
            if self.active.as_ref().is_some_and(|active| active.hash == hash && active.decoder == decoder) {
                self.last_warning = None;
                return Ok(None);
            }
            if allow_background && !scene.videos().is_empty() {
                let path = self.path.clone();
                let (send, take) = std::sync::mpsc::sync_channel(1);
                std::thread::Builder::new().name("valkyrie-scene-validate".into()).spawn(move || {
                    let _ = send.send(Self::compile(&path, scene, decoder, hash));
                })?;
                self.pending = Some(take);
                self.last_warning = None;
                return Ok(None);
            }
            Self::compile(&self.path, scene, decoder, hash)
        });
        match result {
            Ok(Some(scene)) => {
                eprintln!("HUD applied scene loaded: {} scene_hash={:016x}", self.path.display(), scene.hash);
                self.active = Some(scene);
                self.last_warning = None;
                true
            }
            // Unchanged bytes intentionally skip parsing/PNG decoding. Keep a
            // previous warning until a different valid snapshot is loaded.
            Ok(None) => false,
            Err(error) => {
                let message = error.to_string();
                if self.last_warning.as_ref() != Some(&message) {
                    eprintln!("WARN HUD applied scene {}: {message}", self.path.display());
                    self.last_warning = Some(message);
                }
                false
            }
        }
    }

    fn compile(
        path: &Path,
        scene: crate::applied_scene::AppliedScene,
        decoder: Option<Result<PathBuf, String>>,
        hash: u64,
    ) -> io::Result<Option<ActiveScene>> {
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
        let report = config::parse_jsonc(scene.jsonc()).map_err(|error| invalid(error.to_string()))?;
        if let Some(error) = report.diagnostics.first() {
            return Err(invalid(error.to_string()));
        }
        let mut images = BTreeMap::new();
        let mut decoded_bytes = 0;
        for (key, bytes) in scene.images() {
            // The snapshot loader already validates the PNG framing and decode limits.
            let png = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
                .map_err(|error| invalid(format!("invalid PNG resource {key}: {error}")))?
                .into_rgba8();
            decoded_bytes += png.as_raw().len();
            if decoded_bytes > crate::applied_scene::MAX_IMAGE_BYTES {
                return Err(invalid("decoded scene PNG resources exceed 64 MiB".into()));
            }
            images.insert(PathBuf::from(key), png);
        }
        // The snapshot stores normalized resource keys, whereas the renderer
        // looks up the original JSONC PathBuf. Map each original reference to
        // its validated in-memory image without opening any filesystem path.
        fn map_references(nodes: &[crate::config::Node], normalized: &BTreeMap<PathBuf, image::RgbaImage>, mapped: &mut BTreeMap<PathBuf, image::RgbaImage>) -> io::Result<()> {
            for node in nodes {
                match &node.kind {
                    crate::config::NodeKind::Image { path, .. } => {
                        let key = PathBuf::from(path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 image path"))?.replace('\\', "/"));
                        let image = normalized.get(&key).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing in-memory scene image"))?;
                        if !mapped.contains_key(path) { mapped.insert(path.clone(), image.clone()); }
                    }
                    crate::config::NodeKind::Group { children } | crate::config::NodeKind::Fragment { children, .. } => map_references(children, normalized, mapped)?,
                    _ => {}
                }
            }
            Ok(())
        }
        let mut original_paths = BTreeMap::new();
        map_references(report.config.background_media.as_slice(), &images, &mut original_paths)?;
        map_references(&report.config.nodes, &images, &mut original_paths)?;
        let mut video_bytes = 0usize;
        for bytes in scene.videos().values() {
            video_bytes = video_bytes.checked_add(bytes.len()).filter(|n| *n <= crate::applied_scene::MAX_VIDEO_BYTES)
                .ok_or_else(|| invalid("scene MP4 resources exceed 8 MiB".into()))?;
            if bytes.len() > crate::video::MAX_MP4_BYTES { return Err(invalid("MP4 resource exceeds decoder limit".into())); }
        }
        fn map_videos(
            nodes: &[config::Node],
            framing: crate::video::Framing,
            bytes: &BTreeMap<String, Vec<u8>>,
            decoder: &Option<Result<PathBuf,String>>,
            mapped: &mut crate::video::FrameSources,
        ) -> io::Result<()> {
            for node in nodes {
                match &node.kind {
                    config::NodeKind::Video { path, .. } => {
                        let original = (path.clone(), framing);
                        if mapped.contains_key(&original) { continue; }
                        let normalized = path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 video key"))?.replace('\\', "/");
                        let stored = bytes.get(&normalized).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing in-memory MP4 resource"))?;
                        let source = crate::video::VideoFrameSource::open_framed(stored, || decoder.clone()
                            .unwrap_or_else(|| Err("未设置外置 FFmpeg".into())), framing)
                            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("cannot start MP4 decoder {normalized}: {err}")))?;
                        mapped.insert(original, std::sync::Arc::new(source));
                    }
                    config::NodeKind::Group { children } | config::NodeKind::Fragment { children, .. } => map_videos(children, framing, bytes, decoder, mapped)?,
                    _ => {}
                }
            }
            Ok(())
        }
        let mut mapped_videos = crate::video::FrameSources::new();
        map_videos(report.config.background_media.as_slice(), crate::video::Framing::Background(report.config.background_view), scene.videos(), &decoder, &mut mapped_videos)?;
        map_videos(&report.config.nodes, crate::video::Framing::Layer, scene.videos(), &decoder, &mut mapped_videos)?;
        let renderer = ConfigRenderer::from_editor_with_videos(report.config, path, &original_paths, &mapped_videos);
        if let Some(error) = renderer.diagnostics().first() {
            return Err(invalid(error.to_string()));
        }
        if renderer.usable_node_count() == 0 {
            return Err(invalid("no usable render nodes".into()));
        }
        Ok(Some(ActiveScene { hash, decoder, renderer }))
    }
}

pub struct ConfigReload {
    candidates: Vec<Candidate>,
    active: Option<(usize, ConfigRenderer)>,
    next_poll: Instant,
}

impl ConfigReload {
    /// Resolve candidate paths and try to compile an initial renderer. A missing
    /// or invalid override can still be repaired while the process is running.
    fn new(explicit_path: PathBuf) -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let exe_dir = exe.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable has no parent directory",
            )
        })?;
        let explicit_path = Some(std::path::absolute(explicit_path)?);
        Ok(Self::from_candidates(candidate_paths(
            exe_dir,
            explicit_path,
        )))
    }

    pub fn renderer(&self) -> Option<&ConfigRenderer> {
        self.active.as_ref().map(|(_, renderer)| renderer)
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.active
            .as_ref()
            .map(|(index, _)| self.candidates[*index].path.as_path())
    }

    /// Returns true only after installing a usable renderer. Call from the
    /// frame loop, and force a redraw on true even if telemetry is unchanged.
    pub fn poll(&mut self) -> bool {
        self.poll_at(Instant::now())
    }

    fn from_candidates(candidates: Vec<Candidate>) -> Self {
        let mut this = Self {
            candidates,
            active: None,
            next_poll: Instant::now(),
        };
        this.check(true);
        this.next_poll = Instant::now() + POLL_INTERVAL;
        this
    }

    fn poll_at(&mut self, now: Instant) -> bool {
        if now < self.next_poll {
            return false;
        }
        self.next_poll = now + POLL_INTERVAL;
        self.check(false)
    }

    fn check(&mut self, startup: bool) -> bool {
        let count = self
            .active
            .as_ref()
            .map_or(self.candidates.len(), |(i, _)| i + 1);
        for (index, candidate) in self.candidates.iter_mut().take(count).enumerate() {
            if let Some(renderer) = candidate.check(startup) {
                eprintln!("HUD config active: {}", candidate.path.display());
                self.active = Some((index, renderer));
                return true;
            }
        }
        false
    }
}

fn candidate_paths(exe_dir: &Path, explicit: Option<PathBuf>) -> Vec<Candidate> {
    // Cargo's target/debug and target/<triple>/debug builds run against the
    // project tree while packaged builds resolve paths next to their executable.
    let dev_root = exe_dir
        .ancestors()
        .find(|p| p.ends_with("debug") || p.ends_with("release"))
        .and_then(|profile| profile.ancestors().find(|p| p.ends_with("target")))
        .and_then(Path::parent);
    let mut candidates = Vec::new();
    let mut add = |path, optional| {
        if !candidates.iter().any(|c: &Candidate| c.path == path) {
            candidates.push(Candidate::new(path, optional));
        }
    };
    if let Some(path) = explicit {
        add(path, false);
    } else {
        add(exe_dir.join(USER_CONFIG), true);
        if let Some(root) = dev_root {
            add(root.join(USER_CONFIG), true);
        }
    }
    add(exe_dir.join(DEFAULT_CONFIG), dev_root.is_some());
    if let Some(root) = dev_root {
        add(root.join(DEFAULT_CONFIG), false);
    } else {
        // An isolated CARGO_TARGET_DIR has no `target` ancestor in the checkout.
        // Keep the executable-relative candidates first, including for packaged builds.
        add(crate::project_root::resource_root().join(DEFAULT_CONFIG), false);
    }
    candidates
}

struct Candidate {
    path: PathBuf,
    optional: bool,
    assets: Vec<PathBuf>,
    observed: Option<Snapshot>,
    attempted: Option<Snapshot>,
}

impl Candidate {
    fn new(path: PathBuf, optional: bool) -> Self {
        Self {
            path,
            optional,
            assets: Vec::new(),
            observed: None,
            attempted: None,
        }
    }

    fn check(&mut self, startup: bool) -> Option<ConfigRenderer> {
        let mut snapshot = Snapshot::read(&self.path, &self.assets);
        if !startup && self.observed.as_ref() != Some(&snapshot) {
            self.observed = Some(snapshot);
            return None;
        }
        if self.attempted.as_ref() == Some(&snapshot) {
            return None;
        }

        // Avoid opening a non-regular path or repeatedly reporting a missing override.
        if let Fingerprint::Unavailable(error) = snapshot.config {
            let was_missing = self
                .attempted
                .as_ref()
                .is_none_or(|s| s.config == Fingerprint::Unavailable(io::ErrorKind::NotFound));
            if !(self.optional && was_missing && error == io::ErrorKind::NotFound) {
                eprintln!(
                    "WARN HUD config {}: {}",
                    self.path.display(),
                    io::Error::from(error)
                );
            }
            self.finish(snapshot);
            return None;
        }

        let report = config::load_config(&self.path);
        let after_parse = Snapshot::read(&self.path, &self.assets);
        if after_parse != snapshot {
            // Do not count a sample taken during compilation toward debounce.
            self.observed = None;
            return None;
        }
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                eprintln!("WARN HUD config {error}");
                self.finish(snapshot);
                return None;
            }
        };

        let assets: Vec<_> = ConfigRenderer::asset_paths(&report.config, &self.path)
            .into_iter()
            .collect();
        if self.assets != assets {
            self.assets = assets;
            let previous_config = snapshot.config;
            snapshot = Snapshot::read(&self.path, &self.assets);
            if snapshot.config != previous_config {
                self.observed = None;
                return None;
            }
            if !startup {
                self.observed = Some(snapshot);
                return None;
            }
        }
        let renderer = ConfigRenderer::new(report.config, &self.path);
        if Snapshot::read(&self.path, &self.assets) != snapshot {
            self.observed = None;
            return None;
        }
        self.finish(snapshot);
        for diagnostic in report.diagnostics.iter().chain(renderer.diagnostics()) {
            eprintln!("WARN HUD config {diagnostic}");
        }
        if renderer.usable_node_count() == 0 {
            eprintln!(
                "WARN HUD config {}: no usable render nodes",
                self.path.display()
            );
            return None;
        }
        Some(renderer)
    }

    fn finish(&mut self, snapshot: Snapshot) {
        self.observed = Some(snapshot.clone());
        self.attempted = Some(snapshot);
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Snapshot {
    config: Fingerprint,
    assets: Vec<Fingerprint>,
}

impl Snapshot {
    fn read(path: &Path, assets: &[PathBuf]) -> Self {
        let config = Fingerprint::read(path, MAX_CONFIG_BYTES as u64);
        let assets = if matches!(config, Fingerprint::Content(_)) {
            assets
                .iter()
                .map(|p| Fingerprint::read(p, MAX_ASSET_BYTES))
                .collect()
        } else {
            Vec::new()
        };
        Self { config, assets }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Fingerprint {
    Unavailable(io::ErrorKind),
    Oversize,
    Content(u64),
}

impl Fingerprint {
    fn read(path: &Path, limit: u64) -> Self {
        let fingerprint = || {
            let metadata = fs::metadata(path)?;
            if !metadata.is_file() {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            if metadata.len() > limit {
                return Ok(Self::Oversize);
            }
            // Hash bytes, not timestamps, so equal-size edits and replacements
            // with a preserved modification time still invalidate the renderer.
            let mut file = File::open(path)?.take(limit + 1);
            let mut hash = DefaultHasher::new();
            let mut buffer = [0; 32 * 1024];
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                hash.write(&buffer[..count]);
            }
            if file.limit() == 0 {
                return Ok(Self::Oversize);
            }
            (limit + 1 - file.limit()).hash(&mut hash);
            Ok(Self::Content(hash.finish()))
        };
        fingerprint().unwrap_or_else(|error: io::Error| Self::Unavailable(error.kind()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::HudState;
    use image::{Rgb, RgbImage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const IMAGE: &str = r#"{"version":1,"nodes":[{"id":"img","type":"image","path":"asset.png","width":1,"height":1}]}"#;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let path = std::env::temp_dir().join(format!(
                    "valkyrie-hud-reload-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed),
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rect(color: &str) -> String {
        format!(
            r##"{{"version":1,"nodes":[{{"id":"r","type":"rect","width":1,"height":1,"color":"#{color}"}}]}}"##
        )
    }

    fn write(path: &Path, text: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn tick(reload: &mut ConfigReload) -> bool {
        reload.poll_at(reload.next_poll)
    }

    fn pixel(reload: &ConfigReload) -> [u8; 3] {
        let frame = reload.renderer().unwrap().render(&HudState::default());
        frame.get_pixel(0, 0).0
    }

    #[test]
    fn development_paths_and_explicit_override() {
        let dir = TestDir::new();
        let exe_dir = dir.path("target/x86_64-pc-windows-msvc/debug/deps");
        let default = dir.path(DEFAULT_CONFIG);
        let dev_user = dir.path(USER_CONFIG);
        let exe_user = exe_dir.join(USER_CONFIG);
        let explicit = dir.path("override.jsonc");
        write(&default, rect("FF0000"));
        let reload = ConfigReload::from_candidates(candidate_paths(&exe_dir, None));
        assert_eq!(reload.active_path(), Some(default.as_path()));
        write(&dev_user, rect("00FF00"));
        let reload = ConfigReload::from_candidates(candidate_paths(&exe_dir, None));
        assert_eq!(reload.active_path(), Some(dev_user.as_path()));
        write(&exe_user, rect("0000FF"));
        let reload = ConfigReload::from_candidates(candidate_paths(&exe_dir, None));
        assert_eq!(reload.active_path(), Some(exe_user.as_path()));
        let mut reload =
            ConfigReload::from_candidates(candidate_paths(&exe_dir, Some(explicit.clone())));
        assert_eq!(reload.active_path(), Some(default.as_path()));
        write(&explicit, rect("00FF00"));
        assert!(!tick(&mut reload));
        assert!(tick(&mut reload));
        assert_eq!(reload.active_path(), Some(explicit.as_path()));
        assert_eq!(pixel(&reload), GREEN);
    }

    #[test]
    fn invalid_empty_and_deleted_config_keeps_last_good_until_recovery() {
        let dir = TestDir::new();
        let user = dir.path(USER_CONFIG);
        let default = dir.path(DEFAULT_CONFIG);
        write(&user, rect("00FF00"));
        write(&default, rect("FF0000"));
        let mut reload = ConfigReload::from_candidates(candidate_paths(&dir.0, None));
        assert_eq!(pixel(&reload), GREEN);
        let pending_writes: [&[u8]; 2] = [b"{", br#"{"version":1,"nodes":[]}"#];
        for invalid in pending_writes {
            write(&user, invalid);
            assert!(!tick(&mut reload));
            assert!(!tick(&mut reload));
            assert_eq!(pixel(&reload), GREEN);
        }
        fs::remove_file(&user).unwrap();
        assert!(!tick(&mut reload));
        assert!(!tick(&mut reload));
        assert_eq!(pixel(&reload), GREEN);
        let new_config = rect("0000FF").replace("[", r#"[{"id":"bad","type":"nope"},"#);
        write(&user, new_config);
        assert!(!tick(&mut reload));
        assert!(tick(&mut reload));
        assert_eq!(pixel(&reload), BLUE);
        assert!(!tick(&mut reload));
    }

    #[test]
    fn atomic_replacement_waits_for_two_eligible_matching_polls() {
        let dir = TestDir::new();
        let user = dir.path(USER_CONFIG);
        let replacement = dir.path("replacement.jsonc");
        write(&user, rect("FF0000"));
        let mut reload = ConfigReload::from_candidates(candidate_paths(&dir.0, None));
        write(&replacement, rect("00FF00"));
        fs::rename(&replacement, &user).unwrap();
        let first = reload.next_poll;
        assert!(!reload.poll_at(first - Duration::from_millis(1)));
        assert!(!reload.poll_at(first));
        assert!(!reload.poll_at(first + Duration::from_millis(999)));
        assert_eq!(pixel(&reload), RED);
        write(&replacement, rect("0000FF"));
        fs::rename(&replacement, &user).unwrap();
        assert!(!tick(&mut reload));
        assert_eq!(pixel(&reload), RED);
        assert!(tick(&mut reload));
        assert_eq!(pixel(&reload), BLUE);
    }

    #[test]
    fn image_content_change_deletion_and_recovery() {
        let dir = TestDir::new();
        let user = dir.path(USER_CONFIG);
        let asset = user.with_file_name("asset.png");
        let default = dir.path(DEFAULT_CONFIG);
        write(&user, IMAGE);
        write(&default, rect("FF0000"));
        let mut reload = ConfigReload::from_candidates(candidate_paths(&dir.0, None));
        assert_eq!(pixel(&reload), RED);
        RgbImage::from_pixel(1, 1, Rgb(GREEN)).save(&asset).unwrap();
        assert!(!tick(&mut reload));
        assert!(tick(&mut reload));
        assert_eq!(pixel(&reload), GREEN);
        fs::remove_file(&asset).unwrap();
        assert!(!tick(&mut reload));
        assert!(!tick(&mut reload));
        assert_eq!(pixel(&reload), GREEN);
        RgbImage::from_pixel(1, 1, Rgb(BLUE)).save(&asset).unwrap();
        assert!(!tick(&mut reload));
        assert!(tick(&mut reload));
        assert_eq!(pixel(&reload), BLUE);
        RgbImage::from_pixel(1, 1, Rgb(RED)).save(&asset).unwrap();
        assert!(!tick(&mut reload));
        assert!(tick(&mut reload));
        assert_eq!(pixel(&reload), RED);
    }
}

#[cfg(all(test, windows))]
mod applied_scene_tests {
    use super::*;
    use crate::applied_scene::{self, AppliedScene};
    use crate::hud::HudState;

    const GREEN_RGB: [u8; 3] = [0, 255, 0];
    const BLUE_RGB: [u8; 3] = [0, 0, 255];

    fn rect_config(color: &str) -> String {
        format!(
            r##"{{"version":1,"nodes":[{{"id":"r","type":"rect","width":1,"height":1,"color":"#{color}"}}]}}"##
        )
    }

    fn reload_for(dir: &Path) -> AppliedReload {
        AppliedReload {
            root: dir.to_owned(),
            path: applied_scene::applied_scene_path(dir),
            active: None,
            last_warning: None, attempted_revision: None,
            observed: None,
            observed_ffmpeg: None,
            pending: None,
            decodes: 0,
            next_poll: Instant::now(),
        }
    }

    fn scene_pixel(reload: &AppliedReload) -> [u8; 3] {
        reload
            .active
            .as_ref()
            .expect("an active scene renderer")
            .renderer
            .render(&crate::hud::HudState::default())
            .get_pixel(0, 0)
            .0
    }

    #[test]
    #[ignore = "requires VALKYRIE_FFMPEG and VALKYRIE_TEST_MP4; Windows snapshot IO"]
    fn applied_mp4_snapshot_reloads_mixed_scene_and_cleans_decoder_files() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::thread;

        config::ffmpeg_path().expect("VALKYRIE_FFMPEG");
        let media = PathBuf::from(std::env::var_os("VALKYRIE_TEST_MP4").expect("VALKYRIE_TEST_MP4"));
        let mp4 = fs::read(&media).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "valkyrie-hud-applied-video-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let staged_before: BTreeSet<_> = fs::read_dir(std::env::temp_dir()).unwrap()
            .filter_map(Result::ok).map(|entry| entry.path())
            .filter(|path| path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("valkyrie-hud-{}-", std::process::id())) && n.ends_with(".mp4")))
            .collect();
        let jsonc = r##"{"version":1,"nodes":[{"id":"video","type":"video","path":"loop.mp4","width":440,"height":440,"x":20,"y":20,"fit":"cover"},{"id":"overlay","type":"rect","width":12,"height":12,"x":4,"y":4,"color":"#00FF00"}]}"##;
        let scene = AppliedScene::new_with_media(jsonc.into(), BTreeMap::new(), BTreeMap::from([("loop.mp4".into(), mp4)])).unwrap();
        crate::applied_scene::save_applied_scene(&dir, None, &scene).unwrap();
        let mut reload = reload_for(&dir);
        reload.poll_resolving(Instant::now(), config::ffmpeg_path_in, false);
        assert!(reload.active.is_some(), "applied MP4 snapshot should compile");
        assert_eq!(reload.decodes, 1);
        let first = reload.active.as_ref().unwrap().renderer.render(&HudState::default());
        assert_eq!(first.get_pixel(8, 8).0, [0, 255, 0], "static overlay remains above video");
        let source = reload.active.as_ref().unwrap().renderer.video_sources().into_iter().next().expect("applied MP4 decoder");
        let start_count = source.decoded_frame_count();
        let first_deadline = Instant::now() + Duration::from_secs(5);
        while source.decoded_frame_count() == start_count && Instant::now() < first_deadline { thread::sleep(Duration::from_millis(50)); }
        assert!(source.decoded_frame_count() > start_count, "applied snapshot decoder should produce a frame");
        let first_frame_count = source.decoded_frame_count();
        let start = Instant::now();
        let mut hashes = BTreeSet::new();
        while start.elapsed() < Duration::from_secs(10) {
            let frame = reload.active.as_ref().unwrap().renderer.render(&HudState::default());
            assert_eq!(frame.get_pixel(8, 8).0, [0, 255, 0], "overlay stays constant while video plays");
            use std::hash::{Hash, Hasher};
            let mut hash = DefaultHasher::new(); frame.as_raw().hash(&mut hash); hashes.insert(hash.finish());
            if let Some(error) = source.error() { panic!("applied MP4 decoder error: {error}"); }
            thread::sleep(Duration::from_millis(80));
        }
        let end_count = source.decoded_frame_count();
        assert!(hashes.len() >= 3, "expected changing applied video frames: {}", hashes.len());
        assert!(end_count > first_frame_count + 40, "decoder must continue producing frames for multiple loop durations: first={first_frame_count} end={end_count}");
        drop(source);
        drop(reload);
        let staged_after = || -> BTreeSet<_> { fs::read_dir(std::env::temp_dir()).unwrap()
            .filter_map(Result::ok).map(|entry| entry.path())
            .filter(|path| path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("valkyrie-hud-{}-", std::process::id())) && n.ends_with(".mp4")))
            .collect() };
        let cleanup = Instant::now() + Duration::from_secs(2);
        while staged_after() != staged_before && Instant::now() < cleanup { thread::sleep(Duration::from_millis(15)); }
        assert_eq!(staged_after(), staged_before, "applied snapshot decoder MP4 must be removed on reload drop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn unchanged_video_snapshot_retries_on_decoder_selection_change() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vh-video-reload-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let green = AppliedScene::new(rect_config("00FF00"), BTreeMap::new()).unwrap();
        applied_scene::save_applied_scene(&dir, None, &green).unwrap();
        let mut reload = reload_for(&dir);
        reload.poll(reload.next_poll);
        let text = r#"{"version":1,"nodes":[{"id":"v","type":"video","path":"loop.mp4","width":1,"height":1}]}"#;
        let bytes = b"\0\0\0\x0cftyp\0\0\0\0".to_vec();
        let video = AppliedScene::new_with_media(text.into(), BTreeMap::new(), BTreeMap::from([("loop.mp4".into(), bytes)])).unwrap();
        applied_scene::save_applied_scene(&dir, Some(&green), &video).unwrap();
        let unavailable = |_| Err("no configured decoder".into());
        reload.poll_with_decoder(reload.next_poll, |_: &Path| unavailable(()));
        assert_eq!(reload.decodes, 2);
        assert_eq!(scene_pixel(&reload), GREEN_RGB);
        reload.poll_with_decoder(reload.next_poll, |_: &Path| unavailable(()));
        assert_eq!(reload.decodes, 2, "no need to retry an unchanged missing decoder each tick");
        let newly_selected = dir.join("not a real FFmpeg.exe");
        reload.poll_with_decoder(reload.next_poll, |_| Ok(newly_selected.clone()));
        assert_eq!(reload.decodes, 3, "retry once with the changed selection");
        assert!(reload.last_warning.as_ref().unwrap().contains("cannot start MP4 decoder"));
        assert_eq!(scene_pixel(&reload), GREEN_RGB, "a bad decoder keeps the last good renderer");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unchanged_snapshot_skips_decode_and_bad_bytes_keep_active_scene() {
        let dir = std::env::temp_dir().join(format!(
            "valkyrie-hud-scene-poll-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let mut reload = reload_for(&dir);
        let green = AppliedScene::new(rect_config("00FF00"), BTreeMap::new()).unwrap();
        applied_scene::save_applied_scene(&dir, None, &green).unwrap();

        reload.poll(Instant::now());
        assert_eq!(reload.decodes, 1, "first load decodes the new snapshot");
        assert_eq!(scene_pixel(&reload), GREEN_RGB);
        assert!(reload.last_warning.is_none());

        reload.poll(reload.next_poll);
        assert_eq!(reload.decodes, 1, "unchanged bytes must not be decoded again");
        assert_eq!(scene_pixel(&reload), GREEN_RGB);

        fs::write(reload.path.clone(), b"not json").unwrap();
        reload.poll(reload.next_poll);
        assert_eq!(reload.decodes, 2, "changed bytes are decoded exactly once");
        assert_eq!(
            scene_pixel(&reload),
            GREEN_RGB,
            "corrupt snapshot must keep the previous renderer"
        );
        assert!(reload.last_warning.is_some());

        reload.poll(reload.next_poll);
        assert_eq!(reload.decodes, 2, "unchanged corrupt bytes must not be re-decoded");
        assert_eq!(scene_pixel(&reload), GREEN_RGB);

        fs::remove_file(reload.path.clone()).unwrap();
        reload.poll(reload.next_poll);
        assert_eq!(reload.decodes, 2, "a missing snapshot needs no decode");
        assert_eq!(scene_pixel(&reload), GREEN_RGB);
        assert!(reload.last_warning.is_some());

        let blue = AppliedScene::new(rect_config("0000FF"), BTreeMap::new()).unwrap();
        applied_scene::save_applied_scene(&dir, None, &blue).unwrap();
        reload.next_poll = Instant::now();
        reload.poll(Instant::now());
        assert_eq!(reload.decodes, 3, "a recreated snapshot is decoded once");
        assert_eq!(
            scene_pixel(&reload),
            BLUE_RGB,
            "recovery must install the new renderer"
        );
        assert!(reload.last_warning.is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
