//! Windows file-only Media Foundation source. The DLLs are loaded from
//! System32 on demand so Windows N without the Media Feature Pack still runs.
use super::{Framing, MAX_FPS, Shared, publish};
use image::{Rgba, RgbaImage};
use std::{
    io, os::windows::ffi::OsStrExt, path::Path, sync::atomic::Ordering,
    thread, time::{Duration, Instant},
};
use libloading::os::windows::Library;
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
            StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
        },
    },
    core::{GUID, HRESULT, Interface, PCWSTR},
    Win32::System::Variant::VT_I8,
};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const SYSTEM32_ONLY: u32 = 0x0000_0800;
const MAX_PIXELS: u64 = 4096 * 2304;
const MAX_DIMENSION: u32 = 4096;

fn io_error(stage: &str, error: windows::core::Error) -> io::Error {
    let kind = if error.code() == MF_E_TOPO_CODEC_NOT_FOUND || error.code() == MF_E_INVALIDMEDIATYPE || error.code() == MF_E_TOPO_CANNOT_CONNECT {
        io::ErrorKind::Unsupported
    } else {
        io::ErrorKind::InvalidData
    };
    io::Error::new(kind, format!("{stage} ({:#010X})", error.code().0 as u32))
}
fn local_unavailable(stage: &str, error: libloading::Error) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("{stage}: {error}"))
}

struct Apartment;
impl Apartment {
    fn enter() -> io::Result<Self> {
        // This is a newly created, privately owned decoder worker.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
            .map_err(|error| io_error("COM decoder thread initialization", error))?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

struct Framework {
    platform: Library,
    reader: Library,
    shutdown: unsafe extern "system" fn() -> HRESULT,
}

impl Framework {
    fn startup() -> io::Result<Self> {
        // Restrict both the initial DLL and transitive Windows resolution to
        // System32. Neither PATH nor an adjacent decoder DLL is trusted.
        unsafe {
            let platform = Library::load_with_flags("mfplat.dll", SYSTEM32_ONLY)
                .map_err(|e| local_unavailable("Media Foundation platform unavailable", e))?;
            let reader = Library::load_with_flags("mfreadwrite.dll", SYSTEM32_ONLY)
                .map_err(|e| local_unavailable("Media Foundation reader unavailable", e))?;
            let startup = *platform.get::<unsafe extern "system" fn(u32, u32) -> HRESULT>(b"MFStartup\0")
                .map_err(|e| local_unavailable("Media Foundation startup unavailable", e))?;
            let shutdown = *platform.get(b"MFShutdown\0")
                .map_err(|e| local_unavailable("Media Foundation shutdown unavailable", e))?;
            startup(MF_VERSION, MFSTARTUP_NOSOCKET).ok()
                .map_err(|e| io_error("Media Foundation startup", e))?;
            Ok(Self { platform, reader, shutdown })
        }
    }

    fn open(&self, path: &Path) -> io::Result<(IMFSourceReader, Geometry)> {
        type OpenFile = unsafe extern "system" fn(MF_FILE_ACCESSMODE, MF_FILE_OPENMODE, MF_FILE_FLAGS, PCWSTR, *mut Option<IMFByteStream>) -> HRESULT;
        type Attributes = unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT;
        type MediaType = unsafe extern "system" fn(*mut Option<IMFMediaType>) -> HRESULT;
        type Reader = unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut Option<IMFSourceReader>) -> HRESULT;
        // The input is our own bounded staging file. A byte stream avoids URL
        // resolution and prevents a source argument from requesting networking.
        let path_utf16: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let open = self.platform.get::<OpenFile>(b"MFCreateFile\0")
                .map_err(|e| local_unavailable("Media Foundation file support unavailable", e))?;
            let attributes = self.platform.get::<Attributes>(b"MFCreateAttributes\0")
                .map_err(|e| local_unavailable("Media Foundation attributes unavailable", e))?;
            let media_type = self.platform.get::<MediaType>(b"MFCreateMediaType\0")
                .map_err(|e| local_unavailable("Media Foundation media type unavailable", e))?;
            let reader = self.reader.get::<Reader>(b"MFCreateSourceReaderFromByteStream\0")
                .map_err(|e| local_unavailable("Media Foundation byte-stream reader unavailable", e))?;
            let failed = |stage| io::Error::other(format!("{stage} returned no object"));
            let mut file = None;
            open(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_NONE, PCWSTR(path_utf16.as_ptr()), &mut file)
                .ok().map_err(|e| io_error("read local MP4", e))?;
            let file = file.ok_or_else(|| failed("MP4 file"))?;
            if let Ok(props) = file.cast::<IMFAttributes>() {
                props.SetString(&MF_BYTESTREAM_CONTENT_TYPE, windows::core::w!("video/mp4"))
                    .map_err(|e| io_error("set local MP4 type", e))?;
            }
            let mut options = None;
            attributes(&mut options, 1).ok().map_err(|e| io_error("configure MP4 reader", e))?;
            let options = options.ok_or_else(|| failed("reader attributes"))?;
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(|e| io_error("configure RGB32 source reader", e))?;
            let mut source = None;
            reader(file.as_raw(), options.as_raw(), &mut source).ok().map_err(|e| io_error("open MP4 container", e))?;
            let source = source.ok_or_else(|| failed("MP4 reader"))?;
            source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .and_then(|()| source.SetStreamSelection(VIDEO, true))
                .map_err(|e| io_error("select first video stream", e))?;
            let native = source.GetNativeMediaType(VIDEO, 0).map_err(|e| io_error("read video metadata", e))?;
            let rotate = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0);
            dimensions(&native)?;
            let mut output = None;
            media_type(&mut output).ok().map_err(|e| io_error("select RGB32", e))?;
            let output = output.ok_or_else(|| failed("RGB32 media type"))?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|()| output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32))
                .and_then(|()| source.SetCurrentMediaType(VIDEO, None, &output))
                .map_err(|e| io_error("negotiate video decoder", e))?;
            Ok((source.clone(), Geometry::new(&source, rotate)?))
        }
    }
}
impl Drop for Framework {
    fn drop(&mut self) { let _ = unsafe { (self.shutdown)() }; }
}

fn dimensions(m: &IMFMediaType) -> io::Result<(u32, u32)> {
    let size = unsafe { m.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|e| io_error("read video size", e))?;
    let w = (size >> 32) as u32;
    let h = size as u32;
    if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "Windows video size exceeds bounded decoder"));
    }
    Ok((w, h))
}

struct Geometry { w: u32, h: u32, pitch: i32, rotate: u32, sar_n: u32, sar_d: u32 }
impl Geometry {
    fn new(source: &IMFSourceReader, rotate: u32) -> io::Result<Self> {
        let ty = unsafe { source.GetCurrentMediaType(VIDEO) }.map_err(|e| io_error("read RGB32 metadata", e))?;
        let (w, h) = dimensions(&ty)?;
        // Uncompressed RGB32 defaults to bottom-up if a decoder omits the attribute.
        let pitch = unsafe { ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map(|v| v as i32).unwrap_or(-(w as i32 * 4));
        let ratio = unsafe { ty.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) }.unwrap_or((1u64 << 32) | 1);
        let (sar_n, sar_d) = ((ratio >> 32) as u32, ratio as u32);
        if pitch.unsigned_abs() < w * 4 || pitch.unsigned_abs() > 4 * MAX_DIMENSION + 4096 ||
           !matches!(rotate, 0 | 90 | 180 | 270) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Windows decoder reported an unsupported layout"));
        }
        Ok(Self {w, h, pitch, rotate, sar_n: sar_n.max(1), sar_d: sar_d.max(1)})
    }

    fn sample(&self, sample: IMFSample, framing: Framing) -> io::Result<RgbaImage> {
        let buf = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| io_error("get RGB32 sample", e))?;
        let mut start = std::ptr::null_mut();
        let mut len = 0;
        // IMFMediaBuffer's linear buffer uses the media-type default stride.
        unsafe { buf.Lock(&mut start, None, Some(&mut len)) }.map_err(|e| io_error("lock RGB32 sample", e))?;
        let required = (self.pitch.unsigned_abs() as usize) * (self.h as usize - 1) + self.w as usize * 4;
        let result = if start.is_null() || (len as usize) < required {
            Err(io::Error::new(io::ErrorKind::InvalidData, "truncated RGB32 sample"))
        } else {
            // The lock supplies a region of len bytes; all row accesses are
            // bounded against it and copied before the matching unlock.
            Ok(self.compose(unsafe { std::slice::from_raw_parts(start, required) }, framing))
        };
        let _ = unsafe { buf.Unlock() };
        result
    }

    fn compose(&self, rgb: &[u8], framing: Framing) -> RgbaImage {
        let stride = self.pitch.unsigned_abs() as usize;
        let natural_w = u64::from(self.w) * u64::from(self.sar_n);
        let natural_h = u64::from(self.h) * u64::from(self.sar_d);
        let (left, top, crop_w, crop_h, mut w, mut h) = match framing {
            Framing::Layer | Framing::SourcePreview if natural_w >= natural_h =>
                (0, 0, self.w, self.h, 480, ((natural_h * 480 / natural_w) as u32).max(1)),
            Framing::Layer | Framing::SourcePreview =>
                (0, 0, self.w, self.h, ((natural_w * 480 / natural_h) as u32).max(1), 480),
            Framing::Background(view) if view == Default::default() => {
                let (cw,ch) = if natural_w >= natural_h {
                    (((natural_h / u64::from(self.sar_n)) as u32).clamp(1,self.w),self.h)
                } else {
                    (self.w,((natural_w / u64::from(self.sar_d)) as u32).clamp(1,self.h))
                };
                ((self.w-cw)/2,(self.h-ch)/2,cw,ch,480,480)
            }
            Framing::Background(mut view) => {
                // Crop in source storage; translate pan from the final,
                // oriented picture before rotating to the display.
                (view.pan_x, view.pan_y) = match self.rotate {
                    90 => (-view.pan_y, view.pan_x),
                    180 => (-view.pan_x, -view.pan_y),
                    270 => (view.pan_y, -view.pan_x),
                    _ => (view.pan_x, view.pan_y),
                };
                let aspect = f64::from(self.sar_n) / f64::from(self.sar_d);
                let [_, _, cw, ch] = view.window(self.w,self.h,aspect);
                let (cw,ch) = (cw as u32,ch as u32);
                let left = (self.w - cw) * (1000 + view.pan_x) as u32 / 2000;
                let top = (self.h - ch) * (1000 + view.pan_y) as u32 / 2000;
                (left,top,cw,ch,480,480)
            }
        };
        let source = |x: u32, y: u32| {
            let x = left + x;
            let y = y + top;
            let row = if self.pitch < 0 { self.h - 1 - y } else { y };
            let i = row as usize * stride + x as usize * 4;
            Rgba([rgb[i + 2], rgb[i + 1], rgb[i], 255])
        };
        let resized = if framing == Framing::SourcePreview {
            // Never allocate a second full native RGBA frame for the one
            // preview thumbnail. Sample inside the already bounded MF lock.
            let nearest = |i, output, input| ((i * 2 + 1) * input / (output * 2)) as u32;
            RgbaImage::from_fn(w,h,|x,y| source(nearest(x,w,crop_w),nearest(y,h,crop_h)))
        } else {
            let img = RgbaImage::from_fn(crop_w,crop_h,source);
            image::imageops::resize(&img,w,h,image::imageops::FilterType::CatmullRom)
        };
        let resized = match self.rotate {
            90 => image::imageops::rotate270(&resized),
            180 => image::imageops::rotate180(&resized),
            270 => image::imageops::rotate90(&resized),
            _ => resized,
        };
        if self.rotate == 90 || self.rotate == 270 { std::mem::swap(&mut w, &mut h); }
        if framing != Framing::Layer { return resized; }
        let mut out = RgbaImage::from_pixel(480, 480, Rgba([0, 0, 0, 255]));
        image::imageops::replace(&mut out, &resized, i64::from((480 - w) / 2), i64::from((480 - h) / 2));
        out
    }
}

fn rewind(source: &IMFSourceReader) -> io::Result<()> {
    let at_zero = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
        vt: VT_I8, Anonymous: PROPVARIANT_0_0_0 { hVal: 0 }, ..Default::default()
    }) }};
    unsafe { source.SetCurrentPosition(&GUID::zeroed(), &at_zero) }.map_err(|e| io_error("rewind MP4", e))
}

pub fn run(path: &Path, shared: &Shared, framing: Framing) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let platform = Framework::startup()?;
    let (reader, mut geometry) = platform.open(path)?;
    let mut start_pts = None;
    let mut start = Instant::now();
    let mut publish_at = start;
    let mut last_pts = None;
    let mut last_step = Duration::from_millis(40);
    while !shared.stop.load(Ordering::Acquire) {
        let (mut flags, mut timestamp, mut sample) = (0, 0, None);
        unsafe { reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample)) }
            .map_err(|e| io_error("decode MP4 sample", e))?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Windows MP4 decoder reported a stream error"));
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            geometry = Geometry::new(&reader, geometry.rotate)?;
        }
        if let Some(sample) = sample {
            let first = *start_pts.get_or_insert_with(|| { start = Instant::now(); timestamp });
            if let Some(last) = last_pts {
                let delta = timestamp.saturating_sub(last);
                if (1..=10_000_000).contains(&delta) { last_step = Duration::from_nanos(delta as u64 * 100); }
            }
            last_pts = Some(timestamp);
            let delta = timestamp.saturating_sub(first).max(0) as u64;
            let target = start.checked_add(Duration::from_nanos(delta.saturating_mul(100)))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unusable video timestamp"))?;
            if !pause_until(target, shared) { return Ok(()); }
            if target >= publish_at || shared.decoded_frames.load(Ordering::Relaxed) == 0 {
                let frame = geometry.sample(sample, framing)?;
                publish(shared, frame);
                if framing == Framing::SourcePreview { return Ok(()); }
                publish_at = target + MAX_FPS;
            }
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            let pts = last_pts.take().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "MP4 video stream has no frames"))?;
            let delta = pts.saturating_sub(start_pts.unwrap_or(pts)).max(0) as u64;
            let until = start.checked_add(Duration::from_nanos(delta.saturating_mul(100))).and_then(|t| t.checked_add(last_step))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unusable last video timestamp"))?;
            if !pause_until(until, shared) { return Ok(()); }
            rewind(&reader)?;
            start_pts = None;
            publish_at = Instant::now();
        }
    }
    Ok(())
}


fn pause_until(target: Instant, shared: &Shared) -> bool {
    while !shared.stop.load(Ordering::Acquire) {
        let delay = target.saturating_duration_since(Instant::now());
        if delay.is_zero() { return true; }
        thread::sleep(delay.min(Duration::from_millis(15)));
    }
    false
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_pan_is_applied_in_display_orientation_to_uncropped_source() {
        // An unrotated 12x4 buffer has three bands: red/green/blue.
        let mut pixels = Vec::new();
        for _ in 0..4 {
            for x in 0..12 {
                pixels.extend_from_slice(if x<4 { &[0,0,255,0] } else if x<8 { &[0,255,0,0] } else { &[255,0,0,0] });
            }
        }
        let g=Geometry {w:12,h:4,pitch:48,rotate:90,sar_n:1,sar_d:1};
        let adjust = |pan_y| Framing::Background(crate::config::BackgroundView {zoom:150,pan_x:0,pan_y});
        assert_eq!(g.compose(&pixels,adjust(-1000)).get_pixel(240,240).0,[0,0,255,255]);
        assert_eq!(g.compose(&pixels,adjust(1000)).get_pixel(240,240).0,[255,0,0,255]);
        let thumb=g.compose(&pixels,Framing::SourcePreview);
        assert_eq!(thumb.dimensions(),(160,480));
        assert_eq!(thumb.get_pixel(80,0).0,[0,0,255,255]);
        assert_eq!(thumb.get_pixel(80,479).0,[255,0,0,255]);
        let anamorphic=Geometry {w:12,h:4,pitch:48,rotate:0,sar_n:1,sar_d:2};
        assert_eq!(anamorphic.compose(&pixels,Framing::SourcePreview).dimensions(),(480,320));
    }

    #[test]
    fn signed_rgb_stride_and_rotation_keep_known_color_quadrants() {
        // BGRx data for bottom-up two-by-two image. Test interior pixels
        // away from interpolation edges after placing it on the HUD canvas.
        let bgr = [255,0,0,0, 0,255,255,0, 0,0,255,0, 0,255,0,0];
        let g = Geometry { w: 2, h: 2, pitch: -8, rotate: 90, sar_n: 1, sar_d: 1 };
        let frame = g.compose(&bgr, Framing::Layer);
        // Bicubic interpolation can move a few channel levels even at the
        // edge of a magnified 2-by-2 sample. Test placement, not exact color.
        for (x,y,want) in [
            (30,30, [0,255,0,255]), (450,30, [255,255,0,255]),
            (30,450,[255,0,0,255]), (450,450,[0,0,255,255]),
        ] {
            let got = frame.get_pixel(x,y).0;
            assert!(got.iter().zip(want).all(|(a,b)| a.abs_diff(b) <= 8), "{got:?} versus {want:?}");
        }
    }
}
