//! Valkyrie V360 water-cooling screen driver.
//!
//! Modes:
//!   (no args)        run: stream the live HUD until Ctrl+C or the console closes
//!   preview          render the HUD to PNG without touching the screen
//!   stream <secs>    stream for a fixed number of seconds (used by the tests)

mod applied_scene;
mod config;
mod config_render;
mod config_reload;
mod project_root;
mod device_check;
mod fonts;
mod frame;
mod hid_init;
mod hid_reports;
mod hud;
mod libusb0;
mod telemetry;
mod video;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use device_check::{
    check_display_endpoint, check_interface_class, select_display_interface, select_target,
};
use libusb0::LibUsb0;

use project_root::LIBUSB0_PATH;

/// Frames per second pushed to the panel.
const FPS: f64 = 4.0;
/// Keep-alive interval in frames.
const COMMIT_EVERY: u64 = 30;
/// How often the quiet run mode prints a summary line.
const SUMMARY_EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct FrameReceipt { last: Option<String>, rejected: Option<String> }
impl FrameReceipt {
    fn written(&mut self, revision: String, emit: impl FnOnce(String)) -> bool {
        if self.last.as_ref() != Some(&revision) {
            emit(format!("HUD_SCENE_WRITTEN {revision}"));
            self.last = Some(revision);
            true
        } else {
            false
        }
    }
    fn observe_error(&mut self, revision: Option<&str>, emit: impl FnOnce(String)) {
        if self.rejected.as_deref() != revision {
            emit(format!("HUD_SCENE_REJECTED {}", revision.unwrap_or("clear")));
            self.rejected = revision.map(str::to_owned);
        }
    }
}

#[cfg(test)]
#[test]
fn receipt_acknowledges_each_written_transition_and_keeps_last_good() {
    let mut r=FrameReceipt::default();
    let mut lines=Vec::new();
    for id in ["a","a"] { r.written(id.into(), |s| lines.push(s)); }
    r.observe_error(Some("b"), |s| lines.push(s));
    r.observe_error(Some("b"), |s| lines.push(s));
    r.written("a".into(), |s| lines.push(s));
    r.observe_error(None, |s| lines.push(s));
    r.written("b".into(), |s| lines.push(s));
    r.written("a".into(), |s| lines.push(s));
    assert_eq!(lines, ["HUD_SCENE_WRITTEN a","HUD_SCENE_REJECTED b","HUD_SCENE_REJECTED clear","HUD_SCENE_WRITTEN b","HUD_SCENE_WRITTEN a"]);
}

fn main() {
    if let Some(result) = project_root::flavour_check() {
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let package_check = std::env::args_os().skip(1).eq([std::ffi::OsStr::new("--check-package")]);
    if package_check || cfg!(feature = "portable") {
        if let Err(error) = project_root::verify_portable_package() {
            eprintln!("FAIL: {error}");
            std::process::exit(1);
        }
        if package_check {
            println!("OK portable package assets");
            return;
        }
    }
    let mut args = std::env::args().skip(1);
    let mut mode = String::from("run");
    let mut seconds = 120u64;
    let mut config_path: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => match args.next() {
                Some(path) => config_path = Some(PathBuf::from(path)),
                None => { eprintln!("--config requires a path"); std::process::exit(2); }
            },
            "preview" | "run" | "run-applied" => mode = arg,
            "frames" => {
                mode = arg;
                match args.next() {
                    Some(value) => match value.parse::<u64>() {
                        Ok(n) if n > 0 => seconds = n,
                        _ => { eprintln!("frames requires a positive number of seconds"); std::process::exit(2); }
                    },
                    None => {}
                }
            },
            "stream" => {
                mode = arg;
                match args.next() {
                    Some(value) => match value.parse::<u64>() {
                        Ok(n) if n > 0 => seconds = n,
                        _ => { eprintln!("stream requires a positive number of seconds"); std::process::exit(2); }
                    },
                    None => {}
                }
            },
            _ => { eprintln!("unknown argument '{arg}'; use [run|preview|stream SECONDS|frames SECONDS] [--config PATH]"); std::process::exit(2); }
        }
    }
    match mode.as_str() {
        "preview" => run_preview(config_path),
        "run" => run_stream(None, true, configuration(config_path)),
        "run-applied" => {
            if config_path.is_some() {
                eprintln!("FAIL --config is incompatible with run-applied");
                std::process::exit(2);
            }
            let reload = config_reload::SceneReload::applied_only().unwrap_or_else(|error| {
                eprintln!("FAIL automatic stream: {error}");
                std::process::exit(1);
            });
            run_stream(None, true, reload);
        }
        "stream" => run_stream(Some(Duration::from_secs(seconds)), false, configuration(config_path)),
        "frames" => run_frames(Duration::from_secs(seconds), config_path),
        _ => unreachable!(),
    }
}

fn configuration(path: Option<PathBuf>) -> config_reload::SceneReload {
    let reload = config_reload::SceneReload::new(path).unwrap_or_else(|e| {
        eprintln!("FAIL config: {e}"); std::process::exit(1)
    });
    if reload.renderer().is_none() {
        eprintln!("FAIL config: no usable applied or bundled configuration (or explicit --config)");
        std::process::exit(1);
    }
    reload
}

/// Render the HUD to PNG files without touching the screen.
fn run_preview(config_path: Option<PathBuf>) {
    let reload = configuration(config_path);
    let renderer = reload.renderer().expect("validated initial configuration");

    let mut source = telemetry::TelemetrySource::for_application(telemetry_path());
    let reading = source.poll();
    let state = hud::HudState::from_reading(&reading);
    let canvas = renderer.render_timed(&state, Instant::now());

    // A shipped build must write beside its own executable, not the build tree.
    let out_dir = crate::project_root::resource_root().join("data");
    std::fs::create_dir_all(&out_dir).unwrap();

    // A stale run must not overwrite the healthy preview, so the file names
    // depend on whether the data was fresh.
    let suffix = if state.online { "" } else { "-stale" };

    let hud_path = out_dir.join(format!("hud-preview{suffix}.png"));
    canvas.save(&hud_path).expect("cannot write preview");
    println!("wrote {}", hud_path.display());

    // Safe-area preview: the same picture with the circle outline on top.
    let mut marked = canvas.clone();
    hud::draw_dashed_circle(&mut marked, hud::WHITE);
    let safe_path = out_dir.join(format!("hud-preview{suffix}-safearea.png"));
    marked.save(&safe_path).expect("cannot write safe-area preview");
    println!("wrote {}", safe_path.display());

    println!(
        "state: online={} cpu_temp={:?} gpu_temp={:?} mem={:?}",
        state.online, state.cpu_temp, state.gpu_temp, state.mem_percent
    );
}

/// Render the same frame loop as streaming, but write numbered PNGs instead of
/// USB frames so scene switching and snapshot degradation can be inspected on a
/// machine with no panel attached. Selection, polling and rendering are the
/// production ones; only the hardware writer is replaced.
fn run_frames(duration: Duration, config_path: Option<PathBuf>) {
    let mut reload = configuration(config_path);
    let out_dir = std::env::var_os("VALKYRIE_FRAME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::project_root::resource_root().join("data").join("frames"));
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("FAIL frame dir {}: {e}", out_dir.display());
        std::process::exit(1);
    }
    let mut source = telemetry::TelemetrySource::for_application(telemetry_path());
    let interval = Duration::from_secs_f64(1.0 / FPS);
    let start = Instant::now();
    let deadline = start + duration;
    let mut frames: u64 = 0;
    println!("frames: {} FPS, out={}", FPS, out_dir.display());
    let mut cache = frame::FrameCache::new();

    while Instant::now() < deadline {
        let frame_start = Instant::now();
        let reading = source.poll();
        let state = hud::HudState::from_reading(&reading);
        let changed = reload.poll();
        cache.update(reload.renderer().expect("last valid configuration"), &state, changed);
        let canvas = cache.canvas();
        let png_path = out_dir.join(format!("frame-{frames:04}.png"));
        if let Err(e) = canvas.save(&png_path) {
            eprintln!("FAIL save {}: {e}", png_path.display());
            std::process::exit(1);
        }
        frames += 1;
        use std::hash::{Hash, Hasher};
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        canvas.as_raw().hash(&mut digest);
        let frame_hash = digest.finish();
        let (scene_hash, scene_name) = reload
            .scene_identity()
            .map(|(hash, name)| (format!("{hash:016x}"), name.to_string()))
            .unwrap_or_else(|| ("none".to_string(), "fallback".to_string()));

        println!(
            "TRACE frame={frames} online={} frame_hash={frame_hash:016x} scene_hash={scene_hash} scene={scene_name}",
            reading.online
        );
        if let Some(rest) = interval.checked_sub(frame_start.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    println!("OK frames written={frames}");
}
/// Push the live HUD to the panel.
///
/// `duration` of `None` means "until stopped"; `quiet` suppresses the
/// per-frame log lines so a long run does not flood the console.
fn stream_rate(requested: Option<&str>) -> u32 {
    match requested { Some("6") => 6, Some("8") => 8, _ => 4 }
}

// Retry only a session that already completed the normal write handshake.
// Never repeat a failed claim or reset the USB controller.
fn can_reopen(established: bool, reason: &str, retries: u8, closed: bool) -> bool {
    established && closed && retries < 2 && matches!(reason,"USB write failed"|"keep-alive failed")
}

#[test]
fn bounded_transport_policy() {
    assert_eq!(stream_rate(Some("8")),8);
    assert_eq!(stream_rate(Some("6")),6);
    assert_eq!(stream_rate(Some("99")),4);
    assert!(can_reopen(true,"USB write failed",0,true));
    assert!(can_reopen(true,"keep-alive failed",1,true));
    assert!(!can_reopen(true,"USB write failed",2,true));
    assert!(!can_reopen(false,"USB write failed",0,true));
    assert!(!can_reopen(true,"USB write failed",0,false));
    assert!(!can_reopen(true,"stopped by user",0,true));
}

fn run_stream(duration: Option<Duration>, quiet: bool, mut reload: config_reload::SceneReload) {

    // Ctrl+C (and Ctrl+Break on Windows) requests a clean stop. Closing the
    // console kills the process outright; the OS then releases the USB
    // handles, which is also safe because we never reset the device.
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        if let Err(e) = ctrlc::set_handler(move || {
            stop.store(true, Ordering::SeqCst);
        }) {
            eprintln!("WARN ctrlc handler: {e}");
        }
    }

    // Supervised runs can also be stopped through stdin. This is opt-in so an
    // ordinary command-line run keeps its original behaviour, and it is armed
    // before device setup so a stop request during startup is honoured.
    if duration.is_none() && std::env::var_os("VALKYRIE_STDIN_CONTROL").is_some() {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::stdin().lock().lines() {
                match line {
                    Ok(line)
                        if line.trim().eq_ignore_ascii_case("stop")
                            || line.trim().eq_ignore_ascii_case("quit") =>
                    {
                        stop.store(true, Ordering::SeqCst);
                        return;
                    }
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            // EOF: the supervisor owning this pipe is gone.
            stop.store(true, Ordering::SeqCst);
        });
    }

    let lib = match LibUsb0::load(LIBUSB0_PATH) {
        Ok(lib) => lib,
        Err(e) => {
            eprintln!("FAIL load: {e}");
            std::process::exit(1);
        }
    };
    println!("OK loaded libusb0.dll");
    if let Err(e) = lib.init() {
        eprintln!("FAIL init: {e}");
        std::process::exit(1);
    }
    println!("OK usb_init");

    let mut retries=0u8;
    let mut last_released=false;
    let rate=stream_rate(std::env::var("VALKYRIE_STREAM_FPS").ok().as_deref());
    'connection: loop {
    if retries>0 {
        println!("HUD_RECONNECT {retries}");
        // Give PnP time to enumerate all interfaces. Wait in cancellable slices.
        for tick in 1..=300 {
            if stop.load(Ordering::SeqCst) {
                if last_released {println!("HUD_WAIT_CANCELLED_RELEASED");}
                println!("STREAM DONE");
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
            if tick>=20 && tick%10==0 {
                if let Ok(list)=lib.device_list() {
                    if select_target(&list,|d|lib.descriptor(d)).is_ok() {break;}
                }
            }
        }
        if stop.load(Ordering::SeqCst) {
            if last_released {println!("HUD_WAIT_CANCELLED_RELEASED");}
            return;
        }
    }
    let devices = match lib.device_list() {
        Ok(list) => list,
        Err(e) => {
            eprintln!("FAIL device_list: {e}");
            std::process::exit(1);
        }
    };
    let matched = match select_target(&devices, |d| lib.descriptor(d)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("FAIL {e}");
            std::process::exit(1);
        }
    };
    let device = devices
        .iter()
        .copied()
        .find(|d| {
            let desc = lib.descriptor(*d);
            desc.idVendor == device_check::TARGET_VID && desc.idProduct == device_check::TARGET_PID
        })
        .expect("select_target already proved exactly one match");
    println!(
        "target {:04X}:{:04X} matches = 1 (bus={} address={})",
        device_check::TARGET_VID,
        device_check::TARGET_PID,
        matched.bus,
        matched.address
    );

    let (config, interfaces) = match lib.config_descriptor(device) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("FAIL config_descriptor: {e}");
            std::process::exit(1);
        }
    };
    let _ = config;
    let display = match select_display_interface(&interfaces) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("FAIL {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = check_interface_class(&display) {
        eprintln!("FAIL {e}");
        std::process::exit(1);
    }
    let endpoints = lib.endpoints(&display);
    let ep = match check_display_endpoint(&endpoints) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("FAIL {e}");
            std::process::exit(1);
        }
    };
    let ep_addr = ep.bEndpointAddress;
    let ep_max = ep.wMaxPacketSize;
    println!("OK endpoint 0x{ep_addr:02X} Bulk OUT maxPacket={ep_max}");

    // The display interface is claimed before any HID report is sent, so a
    // busy screen is detected without writing startup commands to it.
    let mut startup = UsbStartup {
        lib: &lib,
        device,
        handle: None,
        channel: None,
    };
    if let Err(e) = startup_sequence(&mut startup) {
        // Report the library's own reason; a busy interface is only one
        // possible cause, so it is not asserted here.
        eprintln!("{e}");
        if e.contains("usb_claim_interface") {
            eprintln!("HINT: the interface claim failed; another program may be holding it");
        }
        std::process::exit(1);
    }
    let handle = startup.handle.expect("startup sequence opened the handle");
    let channel = startup.channel.take().expect("startup sequence opened HID");

    let telemetry_file = telemetry_path();
    let mut bridge = start_bridge(&telemetry_file);
    if stop.load(Ordering::SeqCst) {
        println!("stopping: requested before first frame");
        let released = report_release(&lib, handle, 3);
        bridge.stop_now();
        drop(reload);
        if !released {
            std::process::exit(1);
        }
        return;
    }

    println!("telemetry: {}", telemetry_file.display());
    let mut source = telemetry::TelemetrySource::for_application(&telemetry_file);

    let interval = Duration::from_secs_f64(1.0 / f64::from(rate));
    let start = Instant::now();
    let mut next_metrics=start+Duration::from_secs(5);
    let mut recoded=0u64;
    let mut next_read=start;
    let mut sample=None;
    let deadline = duration.map(|d| start + d);
    let mut next_summary = start + SUMMARY_EVERY;
    let mut frames: u64 = 0;
    let mut frames_since_commit: u64 = 0;
    let mut commits: u64 = 0;
    let mut bytes: u64 = 0;
    let mut last_state: Option<hud::HudState> = None;
    let mut first_frame_done = false;
    let mut established_reported = false;
    let mut receipt = FrameReceipt::default();
    let mut release_failed = false;
    let mut stale_reported = false;
    let mut exit_reason = "deadline reached";
    let mut cache = frame::FrameCache::new();

    // An unbounded run can also be stopped by writing "stop" to stdin. The
    // editor supervises the process through that pipe, which reuses this clean
    // shutdown path instead of terminating the process outright.
    println!("streaming: {} FPS, keep-alive every {COMMIT_EVERY} frames{}",
        rate,
        if duration.is_none() {
            if std::env::var_os("VALKYRIE_STDIN_CONTROL").is_some() {
                ", press Ctrl+C or write 'stop' to stop"
            } else {
                ", press Ctrl+C to stop"
            }
        } else {
            ""
        });

    'stream: loop {
        if stop.load(Ordering::SeqCst) {
            exit_reason = "stopped by user";
            break 'stream;
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                exit_reason = "duration reached";
                break 'stream;
            }
        }

        let frame_start = Instant::now();
        if frame_start>=next_read || sample.is_none() {
            sample=Some(source.poll());
            next_read=frame_start+Duration::from_millis(245);
        }
        let reading=sample.as_ref().unwrap();
        let state = hud::HudState::from_reading(reading);
        if !telemetry::CORE_NO_BRIDGE && !reading.online && !stale_reported {
            stale_reported = true;
            println!(
                "WARN telemetry stale (age={:?}) — showing last known values",
                reading.age
            );
        }
        if reading.online {
            stale_reported = false;
        }

        let changed = reload.poll();
        receipt.observe_error(reload.rejected_revision(), |line| println!("{line}"));
        if cache.update(reload.renderer().expect("last valid configuration"), &state, changed) {
            recoded+=1;
        }
        let full = cache.packet();

        if !first_frame_done {
            for attempt in 1..=2 {
                match write_frame(&lib, handle, full) {
                    Ok(n) => {
                        bytes += n as u64;
                        println!("OK preroll frame {attempt}: {n} bytes");
                    }
                    Err(e) => {
                        eprintln!("FAIL preroll frame {attempt} write: {e}");
                        exit_reason = "preroll write failed";
                        break 'stream;
                    }
                }
            }
            match hid_init::enable_after_first_frame(&channel) {
                Ok(sent) => println!("OK sent {sent} post-first-frame reports"),
                Err(e) => {
                    eprintln!("FAIL post-first-frame reports: {e}");
                    exit_reason = "post-frame handshake failed";
                    break 'stream;
                }
            }
            first_frame_done = true;
        } else {
            match write_frame(&lib, handle, full) {
                Ok(n) => {
                    bytes += n as u64;
                    // The first *normal* frame after the startup handshake is
                    // the first evidence that the panel accepted the stream.
                    let new_scene = receipt.written(reload.output_identity(), |line| println!("{line}"));
                    #[cfg(feature = "sensor-review")]
                    if new_scene {
                        let reason = if reload.renderer().is_some_and(|renderer| renderer.needs_lhm()) { "lhm" } else { "none" };
                        println!("HUD_SENSOR_DEMAND {} {reason}", receipt.last.as_deref().expect("written identity"));
                    }
                    #[cfg(not(feature = "sensor-review"))]
                    let _ = new_scene;
                    if !established_reported {
                        established_reported = true;
                        println!("OK streaming established frame={frames}");
                    }
                }
                Err(e) => {
                    eprintln!("FAIL frame write at frame {frames}: {e}");
                    exit_reason = "USB write failed";
                    break 'stream;
                }
            }
        }

        frames += 1;
        if std::env::var_os("VALKYRIE_TRACE_FRAMES").is_some() {
            use std::hash::{Hash, Hasher};
            let mut digest = std::collections::hash_map::DefaultHasher::new();
            full.hash(&mut digest);
            let frame_hash = digest.finish();
            if let Some((scene_hash, scene_name)) = reload.scene_identity() {
                println!("TRACE written_frame={frames} frame_hash={frame_hash:016x} scene_hash={scene_hash:016x} scene_name={scene_name}");
            } else {
                println!("TRACE written_frame={frames} frame_hash={frame_hash:016x}");
            }
        }
        last_state = Some(state);

        frames_since_commit += 1;
        if frames_since_commit >= COMMIT_EVERY {
            match hid_init::commit(&channel) {
                Ok(()) => {
                    commits += 1;
                    if !quiet {
                        println!("OK commit #{commits} at frame {frames}");
                    }
                }
                Err(e) => {
                    eprintln!("FAIL commit at frame {frames}: {e}");
                    exit_reason = "keep-alive failed";
                    break 'stream;
                }
            }
            frames_since_commit = 0;
        }

        if quiet && Instant::now()>=next_metrics {
            let elapsed=start.elapsed().as_secs_f64();
            println!("HUD_RATE {rate} {:.2} {frames} {recoded}",(frames-1) as f64/elapsed);
            next_metrics=Instant::now()+Duration::from_secs(5);
        }
        // In run mode a single summary line every 30 s is enough to show the
        // program is alive without flooding the console.
        if quiet && Instant::now() >= next_summary {
            next_summary = Instant::now() + SUMMARY_EVERY;
            let uptime = start.elapsed().as_secs_f64();
            println!(
                "running: {uptime:.0}s, {frames} frames, {:.1} fps, {commits} keep-alives, telemetry={}",
                frames as f64 / uptime,
                if reading.online { "online" } else { "stale" }
            );
        }

        let spent = frame_start.elapsed();
        let rest = interval.saturating_sub(spent);
        std::thread::sleep(rest);
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!("stopping: {exit_reason}");
    println!(
        "OK streamed {frames} frames / {bytes} bytes in {elapsed:.1} s ({:.2} fps)",
        if elapsed > 0.0 { frames as f64 / elapsed } else { 0.0 }
    );
    println!("OK frame size {} bytes", frame::FRAME_SIZE);
    println!("OK sent {commits} keep-alive commits (every {COMMIT_EVERY} frames)");
    if let Some(state) = last_state {
        println!(
            "last state: online={} cpu_temp={:?} gpu_temp={:?} mem={:?}",
            state.online, state.cpu_temp, state.gpu_temp, state.mem_percent
        );
    }

    // Release the interface and close the handle. The device is never reset:
    // a USB bus reset makes this controller's firmware hang as VID_0000&PID_0005.
    drop(channel);
    let (released,closed) = release_result(&lib, handle, 3);
    if duration.is_none() && !stop.load(Ordering::SeqCst) &&
        can_reopen(established_reported,exit_reason,retries,closed) {
        bridge.stop_now();
        last_released=released;
        retries+=1;
        continue 'connection;
    }
    if !released {
        release_failed = true;
    }
    println!("STREAM DONE");
    let clean = matches!(
        exit_reason,
        "stopped by user" | "duration reached" | "deadline reached"
    ) && !release_failed;
    // End the bridge before exiting so its own cleanup still runs.
    bridge.stop_now();
    // Process exit skips destructors; drop video decoders before error exit.
    drop(reload);
    if !clean { std::process::exit(1); }
    break 'connection;
    }
}

/// Release the interface, then close the handle, and print one line that
/// reflects both library results. Returns whether both succeeded.
fn report_release(lib: &libusb0::LibUsb0, handle: libusb0::UsbDeviceHandle, number: i32) -> bool {
    release_result(lib,handle,number).0
}
fn release_result(lib:&libusb0::LibUsb0,handle:libusb0::UsbDeviceHandle,number:i32)->(bool,bool){
    let release = lib.release_interface(handle, number);
    let close = lib.close(handle);
    let closed=close.is_ok();
    let success=match (release, close) {
        (Ok(()), Ok(())) => {
            println!("OK released interface {number} and closed the handle");
            true
        }
        (release, close) => {
            if let Err(error) = release {
                println!("FAIL release interface {number}: {error}");
            }
            if let Err(error) = close {
                println!("FAIL close handle: {error}");
            }
            false
        }
    };
    (success,closed)
}

#[cfg(feature = "sensor-review")]
fn telemetry_path() -> PathBuf {
    let Some(path) = std::env::var_os("VALKYRIE_SENSOR_SESSION").map(PathBuf::from) else { return PathBuf::new(); };
    let data = project_root::resource_root().join("data");
    if let Ok(relative) = path.strip_prefix(data) {
        let mut parts = relative.components();
        if let (Some(std::path::Component::Normal(session)), Some(std::path::Component::Normal(name)), None) =
            (parts.next(), parts.next(), parts.next()) {
            if session.to_str().is_some_and(|s| s.starts_with("sensor-session-") &&
                s[15..].bytes().all(|b| b.is_ascii_digit() || b == b'-')) && name == "telemetry.json" { return path; }
        }
    }
    PathBuf::new()
}

#[cfg(not(feature = "sensor-review"))]
fn telemetry_path() -> PathBuf {
    if let Ok(path) = std::env::var("VALKYRIE_TELEMETRY") {
        return PathBuf::from(path);
    }
    // Shipped builds must read telemetry beside their own executable.
    crate::project_root::resource_root()
        .join("data")
        .join("telemetry.json")
}

/// Kill the sensor bridge started for this stream when the stream ends.
struct BridgeGuard(Option<std::process::Child>);

impl BridgeGuard {
    /// End the bridge now, keeping normal Drop semantics out of the way of a
    /// later `process::exit`.
    fn stop_now(&mut self) {
        self.0.take().map(|mut child| {
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(any(feature = "core-no-bridge", feature = "sensor-review"))]
fn start_bridge(_telemetry: &Path) -> BridgeGuard {
    if cfg!(feature = "core-no-bridge") { println!("INFO sensor bridge not bundled (Core)"); }
    BridgeGuard(None)
}

#[cfg(all(test, feature = "core-no-bridge"))]
#[test]
fn core_cannot_start_a_sensor_bridge() {
    // This entry point is completely inert in Core, with no path probing or launch.
    assert!(start_bridge(Path::new("unused-core-telemetry.json")).0.is_none());
}

/// Start the bridge beside the trusted resource root. Management is opt-in so
/// a plain command-line run keeps using an externally managed bridge.
#[cfg(not(any(feature = "core-no-bridge", feature = "sensor-review")))]
fn start_bridge(telemetry: &Path) -> BridgeGuard {
    if std::env::var_os("VALKYRIE_MANAGE_BRIDGE").is_none() {
        return BridgeGuard(None);
    }
    let root = project_root::resource_root();
    let bridge = root.join("runtime").join("lhm").join("lhm-bridge.exe");
    if !bridge.is_file() {
        println!("WARN sensor bridge missing: {}", bridge.display());
        return BridgeGuard(None);
    }
    if let Some(parent) = telemetry.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut command = std::process::Command::new(&bridge);
    command
        .arg(telemetry)
        .arg("1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    match command.spawn() {
        Ok(child) => {
            println!("OK sensor bridge started pid={}", child.id());
            BridgeGuard(Some(child))
        }
        Err(error) => {
            println!("WARN sensor bridge failed: {error}");
            BridgeGuard(None)
        }
    }
}


/// Startup steps with an injectable seam so the order can be verified offline
/// without a device.
trait Startup {
    fn open_usb(&mut self) -> Result<(), String>;
    fn claim_display(&mut self) -> Result<(), String>;
    fn open_hid(&mut self) -> Result<(), String>;
    fn init_hid(&mut self) -> Result<usize, String>;
    fn release_display(&mut self) -> Result<(), String>;
    fn close_usb(&mut self) -> Result<(), String>;
}

/// Claim the display interface first; only then touch HID. Any later failure
/// releases and closes what was already opened.
fn startup_sequence<S: Startup>(s: &mut S) -> Result<(), String> {
    s.open_usb().map_err(|e| format!("FAIL usb_open: {e}"))?;
    if let Err(e) = s.claim_display() {
        let cleanup = s.close_usb();
        return Err(format!(
            "FAIL usb_claim_interface(3): {e}{}",
            cleanup.err().map(|c| format!("; cleanup: {c}")).unwrap_or_default()
        ));
    }
    if let Err(e) = s.open_hid() {
        let release = s.release_display();
        let close = s.close_usb();
        return Err(format!(
            "FAIL hid open: {e}{}{}",
            release.err().map(|c| format!("; release: {c}")).unwrap_or_default(),
            close.err().map(|c| format!("; close: {c}")).unwrap_or_default()
        ));
    }
    if let Err(e) = s.init_hid() {
        let release = s.release_display();
        let close = s.close_usb();
        return Err(format!(
            "FAIL startup reports: {e}{}{}",
            release.err().map(|c| format!("; release: {c}")).unwrap_or_default(),
            close.err().map(|c| format!("; close: {c}")).unwrap_or_default()
        ));
    }
    Ok(())
}

struct UsbStartup<'a> {
    lib: &'a libusb0::LibUsb0,
    device: *mut libusb0::UsbDevice,
    handle: Option<libusb0::UsbDeviceHandle>,
    channel: Option<hid_init::FeatureChannel>,
}

impl Startup for UsbStartup<'_> {
    fn open_usb(&mut self) -> Result<(), String> {
        let handle = self.lib.open(self.device)?;
        println!("OK usb_open");
        self.handle = Some(handle);
        Ok(())
    }

    fn claim_display(&mut self) -> Result<(), String> {
        let handle = self.handle.ok_or_else(|| "usb handle missing".to_string())?;
        self.lib.claim_interface(handle, 3)?;
        println!("OK usb_claim_interface(3)");
        Ok(())
    }

    fn open_hid(&mut self) -> Result<(), String> {
        let channel = hid_init::FeatureChannel::open()?;
        println!("OK opened HID control interface");
        self.channel = Some(channel);
        Ok(())
    }

    fn init_hid(&mut self) -> Result<usize, String> {
        let channel = self.channel.as_ref().ok_or_else(|| "HID channel missing".to_string())?;
        let sent = hid_init::initialize_display(channel)?;
        println!("OK sent {sent} startup feature reports");
        Ok(sent)
    }

    fn release_display(&mut self) -> Result<(), String> {
        match self.handle {
            Some(handle) => self.lib.release_interface(handle, 3),
            None => Ok(()),
        }
    }

    fn close_usb(&mut self) -> Result<(), String> {
        match self.handle.take() {
            Some(handle) => self.lib.close(handle),
            None => Ok(()),
        }
    }
}

/// Write one complete frame in 64 KiB chunks. A short write or any error
/// aborts the stream instead of silently dropping the frame.
fn write_frame(
    lib: &libusb0::LibUsb0,
    device: libusb0::UsbDeviceHandle,
    frame: &[u8],
) -> Result<usize, String> {
    const CHUNK: usize = 65536;
    device_check::write_frame_chunks(
        &mut |part| lib.bulk_write(device, 0x04, part, 5000),
        frame,
        CHUNK,
    )
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        events: Vec<&'static str>,
        fail_at: Option<&'static str>,
    }

    impl Recorder {
        fn step(&mut self, name: &'static str) -> Result<(), String> {
            self.events.push(name);
            if self.fail_at == Some(name) {
                return Err(format!("{name} failed"));
            }
            Ok(())
        }
    }

    impl Startup for Recorder {
        fn open_usb(&mut self) -> Result<(), String> { self.step("open_usb") }
        fn claim_display(&mut self) -> Result<(), String> { self.step("claim") }
        fn open_hid(&mut self) -> Result<(), String> { self.step("open_hid") }
        fn init_hid(&mut self) -> Result<usize, String> {
            self.step("init_hid")?;
            Ok(76)
        }
        fn release_display(&mut self) -> Result<(), String> { self.step("release") }
        fn close_usb(&mut self) -> Result<(), String> { self.step("close") }
    }

    /// The order this code used before the change, kept as a baseline.
    fn old_sequence<S: Startup>(s: &mut S) -> Result<(), String> {
        s.open_hid()?;
        s.init_hid()?;
        s.open_usb()?;
        s.claim_display()
    }

    fn count(events: &[&str], name: &str) -> usize {
        events.iter().filter(|e| **e == name).count()
    }

    #[test]
    fn claim_failure_keeps_the_library_reason() {
        let mut r = Recorder { fail_at: Some("claim"), ..Default::default() };
        let error = startup_sequence(&mut r).unwrap_err();
        assert!(error.contains("claim failed"), "raw reason kept: {error}");
        assert!(error.starts_with("FAIL usb_claim_interface(3):"), "context kept: {error}");
        assert!(!error.contains("another program"), "must not assert who holds it: {error}");
    }

    #[test]
    fn usb_open_failure_touches_nothing_else() {
        let mut r = Recorder { fail_at: Some("open_usb"), ..Default::default() };
        let error = startup_sequence(&mut r).unwrap_err();
        assert!(error.contains("open_usb failed"), "{error}");
        assert_eq!(r.events, ["open_usb"], "no claim, HID or cleanup after a failed open");
    }

    #[test]
    fn claim_failure_sends_no_startup_reports() {
        let mut new = Recorder { fail_at: Some("claim"), ..Default::default() };
        assert!(startup_sequence(&mut new).is_err());
        assert_eq!(new.events, ["open_usb", "claim", "close"]);
        assert_eq!(count(&new.events, "init_hid"), 0);

        let mut old = Recorder { fail_at: Some("claim"), ..Default::default() };
        let _ = old_sequence(&mut old);
        assert_eq!(count(&old.events, "init_hid"), 1, "old order did initialise");
    }

    #[test]
    fn later_failures_release_and_close() {
        let mut r = Recorder { fail_at: Some("open_hid"), ..Default::default() };
        assert!(startup_sequence(&mut r).is_err());
        assert_eq!(r.events, ["open_usb", "claim", "open_hid", "release", "close"]);

        let mut r = Recorder { fail_at: Some("init_hid"), ..Default::default() };
        assert!(startup_sequence(&mut r).is_err());
        assert_eq!(
            r.events,
            ["open_usb", "claim", "open_hid", "init_hid", "release", "close"]
        );
        assert!(r.events.iter().filter(|e| **e == "release").count() == 1);
    }

    #[test]
    fn happy_path_claims_first_and_releases_last() {
        let mut r = Recorder::default();
        startup_sequence(&mut r).unwrap();
        assert_eq!(r.events, ["open_usb", "claim", "open_hid", "init_hid"]);
        assert_eq!(r.events[1], "claim", "claim precedes HID initialisation");
        assert!(!r.events.contains(&"release"), "release only at session end");
    }
}
