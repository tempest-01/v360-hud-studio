//! Bounded silent MP4 decoding: Windows system decoder first; external FFmpeg
//! is attempted only if the system cannot produce a real local video frame.
#[cfg(windows)]
#[path = "video_mf.rs"]
mod media_foundation;
use image::{ImageFormat, RgbaImage};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const MAX_MP4_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_FPS: Duration = Duration::from_millis(80);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
static NEXT_MEDIA_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static WINDOWS_WORKERS: AtomicUsize = AtomicUsize::new(0);
pub const FFMPEG_GUIDANCE: &str = "如系统不能播放，可从 FFmpeg 官网选择 Windows 构建，解压后在编辑器选择 bin/ffmpeg.exe（不会自动下载或安装）。";

#[derive(Clone)]
struct DecodeProblem { kind: io::ErrorKind, message: String }

struct Shared {
    stop: AtomicBool,
    frame: Mutex<Option<Arc<RgbaImage>>>,
    error: Mutex<Option<DecodeProblem>>,
    decoded_frames: AtomicU64,
}
struct Inner {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    media: Arc<StagedMedia>,
    backend: Backend,
}

struct StagedMedia(PathBuf);
impl Drop for StagedMedia {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

#[derive(Clone, Copy)]
enum Backend { Windows, External }

impl Drop for Inner {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Ok(slot) = self.worker.get_mut() {
            if let Some(worker) = slot.take() {
                // Only the external pipeline has a watchdog that can interrupt
                // its decoder; don't block the UI/CLI on an in-process codec.
                if matches!(self.backend, Backend::External) || worker.is_finished() {
                    let _ = worker.join();
                }
            }
        }
    }
}

/// Media slots use different immutable decoder framing. A file reused in
/// both positions may need both decoded crops; its snapshot bytes are shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Framing {
    Layer,
    Background(crate::config::BackgroundView),
    /// Single uncropped display-aspect thumbnail, bounded to 480px per edge.
    /// Used only by the isolated editor framing dialog.
    SourcePreview,
}
pub type FrameSources = std::collections::BTreeMap<(PathBuf, Framing), Arc<VideoFrameSource>>;

#[derive(Clone)]
pub struct VideoFrameSource(Arc<Inner>);

impl VideoFrameSource {
    pub fn open(bytes: &[u8], fallback: impl FnOnce() -> Result<PathBuf, String>) -> io::Result<Self> {
        Self::open_framed(bytes, fallback, Framing::Layer)
    }

    pub fn open_framed(bytes: &[u8], fallback: impl FnOnce() -> Result<PathBuf, String>, framing: Framing) -> io::Result<Self> {
        if bytes.len() > MAX_MP4_BYTES || bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "MP4 文件无效或超出大小限制"));
        }
        // Requiring one complete top-level media-data box and movie metadata
        // avoids suggesting a missing decoder for structurally truncated files.
        check_container(bytes)?;
        let media = Arc::new(StagedMedia(write_private_media(bytes)?));
        let failure = match Self::start(Arc::clone(&media), Backend::Windows, None, framing) {
            Ok(source) => {
                eprintln!("HUD video decoder: Media Foundation");
                return Ok(source);
            }
            Err(error) => error,
        };
        let ffmpeg = fallback().map_err(|reason| {
            // Missing an optional executable should not prevent saving valid
            // draft configuration or reclassify an invalid media file.
            let kind = if failure.kind() == io::ErrorKind::InvalidData {
                io::ErrorKind::InvalidData
            } else {
                io::ErrorKind::Unsupported
            };
            io::Error::new(kind, format!("Windows 未能解出 MP4 首帧：{failure}；{reason}。{FFMPEG_GUIDANCE}"))
        })?;
        Self::start(media, Backend::External, Some(ffmpeg), framing).map(|source| {
            eprintln!("HUD video decoder: external FFmpeg");
            source
        }).map_err(|error| io::Error::new(error.kind(),
            format!("两个解码器均未能打开此 MP4。Windows：{failure}；FFmpeg：{error}。请检查文件是否完整或尝试其他编码。")))
    }

    fn start(media: Arc<StagedMedia>, backend: Backend, ffmpeg: Option<PathBuf>, framing: Framing) -> io::Result<Self> {
        #[cfg(not(windows))]
        if matches!(backend, Backend::Windows) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Windows 系统解码不可用"));
        }
        #[cfg(windows)]
        let lease = if matches!(backend, Backend::Windows) {
            struct Lease;
            impl Drop for Lease {
                fn drop(&mut self) { WINDOWS_WORKERS.fetch_sub(1, Ordering::AcqRel); }
            }
            WINDOWS_WORKERS.try_update(Ordering::AcqRel, Ordering::Acquire,
                |n| (n < 8).then_some(n + 1)).map_err(|_| io::Error::other("Windows decoder workers busy"))?;
            Some(Lease)
        } else { None };

        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            frame: Mutex::new(None),
            error: Mutex::new(None),
            decoded_frames: AtomicU64::new(0),
        });
        let worker_shared = Arc::clone(&shared);
        let worker_media = Arc::clone(&media);
        let handle = thread::Builder::new().name("valkyrie-video-decoder".into()).spawn(move || {
            #[cfg(windows)]
            let _lease = lease;
            match backend {
                #[cfg(windows)]
                Backend::Windows => {
                    if let Err(error) = media_foundation::run(&worker_media.0, &worker_shared, framing) {
                        set_error(&worker_shared, error);
                    }
                }
                #[cfg(not(windows))]
                Backend::Windows => unreachable!(),
                Backend::External => decode_loop(ffmpeg.expect("external decoder path"), &worker_media.0, worker_shared, framing),
            }
        })?;
        let source = Self(Arc::new(Inner { shared, worker: Mutex::new(Some(handle)), media, backend }));
        let timer = Instant::now();
        while timer.elapsed() < PROBE_TIMEOUT {
            if source.frame().is_some() { return Ok(source); }
            if let Some(error) = source.problem() {
                return Err(io::Error::new(error.kind, error.message));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "decoder did not produce a first frame within 5 seconds"))
    }

    pub fn frame(&self) -> Option<Arc<RgbaImage>> {
        self.0.shared.frame.lock().ok()?.clone()
    }

    fn problem(&self) -> Option<DecodeProblem> {
        self.0.shared.error.lock().ok()?.clone()
    }

    pub fn error(&self) -> Option<String> {
        self.problem().map(|e| e.message)
    }

    pub fn decoded_frame_count(&self) -> u64 {
        self.0.shared.decoded_frames.load(Ordering::Relaxed)
    }
}

fn write_private_media(bytes: &[u8]) -> io::Result<PathBuf> {
    for _ in 0..16 {
        let id = NEXT_MEDIA_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("valkyrie-hud-{}-{id}.mp4", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "cannot allocate private MP4 staging file"))
}

fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut command = Command::new(ffmpeg);
    if let Some(directory) = ffmpeg.parent() { command.current_dir(directory); }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

// Bounds-check declared top-level boxes without recursively parsing codec data.
pub fn check_ffmpeg_executable(path: &Path) -> io::Result<()> {
    let mut child = ffmpeg_command(path).arg("-version")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let timer = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut header = [0u8; 15];
                child.stdout.take().ok_or_else(|| io::Error::other("missing version output"))?.read_exact(&mut header)?;
                if &header == b"ffmpeg version " { return Ok(()); }
                return Err(io::Error::new(io::ErrorKind::InvalidData, "所选程序没有返回 FFmpeg 版本"));
            }
            Ok(Some(_)) => return Err(io::Error::other("FFmpeg 版本测试失败")),
            Ok(None) if timer.elapsed() < PROBE_TIMEOUT => thread::sleep(Duration::from_millis(25)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "FFmpeg 版本测试超时")));
            }
        }
    }
}

fn check_container(bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    let (mut moov, mut mdat) = (false, false);
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "MP4 文件不完整或损坏（缺少有效视频数据或信息）");
    while offset < bytes.len() {
        let tail = &bytes[offset..];
        if tail.len() < 8 { return Err(bad()); }
        let short = u32::from_be_bytes(tail[..4].try_into().unwrap());
        let (length, head) = match short {
            0 => (tail.len() as u64, 8),
            1 if tail.len() >= 16 => (u64::from_be_bytes(tail[8..16].try_into().unwrap()),16),
            1 => return Err(bad()),
            n => (u64::from(n), 8),
        };
        let actual = usize::try_from(length).ok().filter(|n| *n >= head && *n <= tail.len()).ok_or_else(bad)?;
        if actual > head {
            moov |= &tail[4..8] == b"moov";
            mdat |= &tail[4..8] == b"mdat";
        }
        offset += actual;
    }
    if moov && mdat { Ok(()) } else { Err(bad()) }
}

fn decode_loop(ffmpeg: PathBuf, media: &Path, shared: Arc<Shared>, framing: Framing) {
    // Exact=1 avoids chroma-alignment silently rolling an edge inward.
    let filter = match framing {
        Framing::Layer => "scale=480:480:force_original_aspect_ratio=decrease,pad=480:480:(ow-iw)/2:(oh-ih)/2,format=rgba".into(),
        Framing::Background(view) if view == Default::default() =>
            "crop=w='min(iw,ih/if(gt(sar,0),sar,1))':h='min(ih,iw*if(gt(sar,0),sar,1))':exact=1,scale=480:480,setsar=1,format=rgba".into(),
        Framing::Background(view) => format!(
            "crop=w='max(1,min(iw,ih/if(gt(sar,0),sar,1))*100/{z})':h='max(1,min(ih,iw*if(gt(sar,0),sar,1))*100/{z})':x='(iw-ow)*{x}/2000':y='(ih-oh)*{y}/2000':exact=1,scale=480:480,setsar=1,format=rgba",
            z=view.zoom, x=1000+view.pan_x, y=1000+view.pan_y),
        Framing::SourcePreview =>
            "scale=w='max(1,min(480,480*dar))':h='max(1,min(480,480/dar))',setsar=1,format=rgba".into(),
    };
    let still = framing == Framing::SourcePreview;
    let mut command = ffmpeg_command(&ffmpeg);
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-protocol_whitelist", "file,pipe"]);
    if !still { command.args(["-stream_loop", "-1", "-re"]); }
    if still || matches!(framing, Framing::Background(view) if view != Default::default()) {
        // Bound the new framing paths without changing existing video limits.
        command.args(["-max_pixels", "16777216"]);
    }
    command.args(["-f", "mov", "-i"]).arg(media);
    command.args(["-map", "0:v:0", "-an", "-vf", &filter]);
    if still { command.args(["-frames:v", "1"]); }
    let mut child = match command.args(["-fps_mode", "passthrough", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(error) => { set_error(&shared, error); return; }
    };
    let Some(stdout) = child.stdout.take() else { let _ = child.kill(); set_error(&shared, io::Error::other("FFmpeg stdout unavailable")); return; };
    let child = Arc::new(Mutex::new(child));
    let watch_child = Arc::clone(&child);
    let watch_shared = Arc::clone(&shared);
    let watchdog = thread::spawn(move || loop {
        if watch_shared.stop.load(Ordering::SeqCst) {
            if let Ok(mut child) = watch_child.lock() { let _ = child.kill(); }
            break;
        }
        let exited = watch_child.lock().ok().and_then(|mut child| child.try_wait().ok()).flatten().is_some();
        if exited { break; }
        thread::sleep(Duration::from_millis(25));
    });
    let result = decode_frames(stdout, &shared, still);
    if let Err(error) = result { set_error(&shared, error); }
    else if !(shared.stop.load(Ordering::SeqCst) || still && shared.decoded_frames.load(Ordering::Relaxed) > 0) { set_error(&shared, io::Error::new(io::ErrorKind::InvalidData, "FFmpeg video stream ended unexpectedly")); }
    shared.stop.store(true, Ordering::SeqCst);
    if let Ok(mut child) = child.lock() { let _ = child.kill(); let _ = child.wait(); }
    let _ = watchdog.join();
}

fn publish(shared: &Shared, frame: RgbaImage) {
    if let Ok(mut slot) = shared.frame.lock() {
        *slot = Some(Arc::new(frame));
        shared.decoded_frames.fetch_add(1, Ordering::Relaxed);
    }
}

fn set_error(shared: &Shared, error: io::Error) {
    if let Ok(mut slot) = shared.error.lock() { *slot = Some(DecodeProblem { kind: error.kind(), message: error.to_string() }); }
}

fn png_frame_len(bytes: &[u8]) -> io::Result<Option<usize>> {
    if bytes.len() < PNG_SIGNATURE.len() { return Ok(None); }
    if &bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "FFmpeg emitted non-PNG frame"));
    }
    let mut at = PNG_SIGNATURE.len();
    loop {
        if bytes.len() < at + 12 { return Ok(None); }
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize;
        let end = at.checked_add(12).and_then(|n| n.checked_add(size))
            .filter(|n| *n <= MAX_FRAME_BYTES)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PNG chunk exceeds frame bound"))?;
        if bytes.len() < end { return Ok(None); }
        if &bytes[at + 4..at + 8] == b"IEND" { return Ok(Some(end)); }
        at = end;
    }
}

fn decode_frames(mut stdout: ChildStdout, shared: &Shared, still: bool) -> io::Result<()> {
    let mut buffer = Vec::with_capacity(256 * 1024);
    let mut chunk = [0u8; 64 * 1024];
    let mut last_publish = Instant::now() - MAX_FPS;
    loop {
        if shared.stop.load(Ordering::SeqCst) { return Ok(()); }
        let n = stdout.read(&mut chunk)?;
        if n == 0 { return Ok(()); }
        buffer.extend_from_slice(&chunk[..n]);
        if buffer.len() > MAX_FRAME_BYTES { return Err(io::Error::new(io::ErrorKind::InvalidData, "video frame buffer exceeds limit")); }
        while let Some(frame_len) = png_frame_len(&buffer)? {
            let encoded: Vec<_> = buffer.drain(..frame_len).collect();
            // Verify the PNG geometry before allocation, even for output
            // from the explicitly configured external executable.
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(480);
            limits.max_image_height = Some(480);
            limits.max_alloc = Some(8 * 1024 * 1024);
            let mut reader = image::ImageReader::with_format(io::Cursor::new(encoded), ImageFormat::Png);
            reader.limits(limits);
            let frame = reader.decode().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?.into_rgba8();
            if !still && frame.dimensions() != (480, 480) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "decoded frame has wrong dimensions"));
            }
            if last_publish.elapsed() >= MAX_FPS {
                if shared.stop.load(Ordering::SeqCst) { return Ok(()); }
                publish(shared, frame);
                last_publish = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_mp4_is_reported_as_bad_file_without_ffmpeg_detection() {
        let incomplete = b"\\0\\0\\0\\x10ftypisom\\0\\0\\0\\0\\0\\0\\0\\x20moov";
        let error = match VideoFrameSource::open(incomplete, || panic!("bad file must not resolve FFmpeg")) {
            Ok(_) => panic!("truncated MP4 cannot open"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn png_stream_parser_handles_chunk_boundaries_and_rejects_oversize() {
        use std::io::Cursor;
        let image = RgbaImage::from_pixel(2, 2, image::Rgba([12, 34, 56, 255]));
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image).write_to(&mut png, ImageFormat::Png).unwrap();
        let bytes = png.into_inner();
        let frame_len = png_frame_len(&bytes).unwrap().unwrap();
        assert_eq!(frame_len, bytes.len());
        assert!(png_frame_len(&bytes[..bytes.len() - 1]).unwrap().is_none());
        let mut invalid = bytes.clone();
        invalid[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(png_frame_len(&invalid).is_err());
    }

    #[test]
    #[ignore = "requires VALKYRIE_FFMPEG and VALKYRIE_TEST_MP4 pointing to a silent animated H.264 MP4"]
    fn ffmpeg_loop_decodes_changing_frames_and_cleans_staging_file() {
        let ffmpeg = PathBuf::from(std::env::var_os("VALKYRIE_FFMPEG").expect("VALKYRIE_FFMPEG"));
        let mp4 = PathBuf::from(std::env::var_os("VALKYRIE_TEST_MP4").expect("VALKYRIE_TEST_MP4"));
        let bytes = fs::read(&mp4).unwrap();
        let source = VideoFrameSource::start(Arc::new(StagedMedia(write_private_media(&bytes).unwrap())), Backend::External, Some(ffmpeg), Framing::Layer).unwrap();
        let staged = source.0.media.0.clone();
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut hashes = std::collections::BTreeSet::new();
        let mut first = None;
        let mut looped = false;
        while Instant::now() < deadline {
            if let Some(frame) = source.frame() {
                use std::hash::{Hash, Hasher};
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                frame.as_raw().hash(&mut hash);
                let value = hash.finish();
                first.get_or_insert(value);
                if hashes.contains(&value) && first == Some(value) && Instant::now() > deadline - Duration::from_secs(7) { looped = true; }
                hashes.insert(value);
            }
            if let Some(error) = source.error() { panic!("decoder failed: {error}"); }
            thread::sleep(Duration::from_millis(80));
        }
        assert!(hashes.len() >= 3, "expected at least three distinct decoded frames");
        assert!(looped, "expected the first-frame hash to recur on a later loop");
        drop(source);
        assert!(!staged.exists(), "staging MP4 must be removed when the decoder owner drops");
    }
}
