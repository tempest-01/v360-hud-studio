//! Supervise the V360 streaming child process and the sensor bridge.
//!
//! The window owns one entry point: start spawns the CLI in unbounded managed
//! mode with a per-session telemetry file, stop writes `stop` on its stdin so
//! it leaves through the existing clean shutdown path, and the bridge the CLI
//! started is ended by the CLI itself. Nothing here kills a process by a PID
//! read from text output.

use serde::Serialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
// The managed CLI already has explicit redirected pipes. A detached console
// subsystem process needs no new hidden console host. Interactive CLI is unchanged.
const DETACHED_PROCESS: u32 = 0x0000_0008;
const TAIL: usize = 240;
const STOP_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Serialize)]
pub struct StreamStatus {
    pub state: String,
    pub message: String,
    pub pid: Option<u32>,
    pub session: u64,
    pub written: Option<String>,
    pub rejected: Option<String>,
    pub bridge: String,
    pub telemetry: String,
    pub telemetry_detail: String,
    pub telemetry_path: String,
    pub sensor: crate::sensor_review::Status,
    pub binary: String,
    pub lines: Vec<String>,
}

struct Inner {
    state: String,
    message: String,
    bridge: String,
    lines: Vec<String>,
    stream: Option<Child>,
    stop_requested: bool,
    quitting: bool,
    session: u64,
    written: Option<String>,
    rejected: Option<String>,
    #[cfg(feature = "sensor-review")]
    sensor_demand: Option<bool>,
    readers: usize,
    reader_error: bool,
    exit_observed: Option<bool>,
    telemetry: PathBuf,
    telemetry_started: bool,
    binary: PathBuf,
}

pub struct Supervisor {
    inner: Arc<Mutex<Inner>>,
    root: PathBuf,
    pub sensor: crate::sensor_review::Control,
}

pub struct Paths {
    pub binary: PathBuf,
    pub telemetry_dir: PathBuf,
}

pub fn paths(root: &Path) -> Paths {
    let mut binary = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("valkyrie-hud.exe")))
        .unwrap_or_else(|| root.join("target/debug/valkyrie-hud.exe"));
    // Development builds search the build tree; a portable package only ever
    // uses the sidecar shipped beside its own executable.
    if !cfg!(feature = "portable") && !binary.is_file() {
        let fallback = root.join("target/debug/valkyrie-hud.exe");
        if fallback.is_file() {
            binary = fallback;
        }
    }
    Paths {
        binary,
        telemetry_dir: root.join("data"),
    }
}

fn session_telemetry(dir: &Path, session: u64) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    dir.join(format!(
        "telemetry-session-{}-{stamp}-{session}.json",
        std::process::id()
    ))
}

fn spawn_reader(inner: Arc<Mutex<Inner>>, session: u64, reader: impl std::io::Read + Send + 'static, protocol: bool) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut read_error = false;
        loop {
            let mut buffer = String::new();
            match reader.read_line(&mut buffer) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    read_error = true;
                    break;
                }
            }
            let line = buffer.trim_end_matches(['\r', '\n']).to_string();
            let mut guard = match inner.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            // A late line from a previous session must never describe the
            // current one.
            if guard.session != session {
                return;
            }
            if protocol { apply_receipt(&mut guard, session, &line); }
            apply_line(&mut guard, &line);
            guard.lines.push(line);
            if guard.lines.len() > TAIL {
                let excess = guard.lines.len() - TAIL;
                guard.lines.drain(..excess);
            }
        }
        if read_error {
            let mut guard = match inner.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if guard.session == session {
                guard.reader_error = true;
            }
        }
        // This session's output is fully drained.
        let mut guard = match inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.session == session && guard.readers > 0 {
            guard.readers -= 1;
        }
    });
}

fn is_terminal(state: &str) -> bool {
    matches!(
        state,
        "stopped" | "stopped-error" | "stop-timeout" | "failed"
    ) || state == "stopping"
}

fn apply_receipt(guard: &mut Inner, session: u64, line: &str) {
    if guard.session != session || guard.stop_requested || guard.exit_observed.is_some() || is_terminal(&guard.state) { return; }
    if matches!(line,"HUD_RECONNECT 1"|"HUD_RECONNECT 2"){
        guard.state="starting".into();
        guard.written=None;
        guard.message="连接中断，正在等待设备恢复（最长 30 秒，可停止）".into();
        return;
    }
    let fingerprint = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(id) = line.strip_prefix("HUD_SCENE_WRITTEN ") {
        if fingerprint(id) || ["personal","default","explicit","unknown"].contains(&id) { guard.written = Some(id.to_owned()); }
    }
    #[cfg(feature = "sensor-review")]
    if let Some((id, demand)) = line.strip_prefix("HUD_SENSOR_DEMAND ").and_then(|rest| rest.split_once(' '))
        && guard.written.as_deref() == Some(id)
    {
        match demand {
            "lhm" => guard.sensor_demand = Some(true),
            "none" => guard.sensor_demand = Some(false),
            _ => {}
        }
    }
    if let Some(id) = line.strip_prefix("HUD_SCENE_REJECTED ") {
        if id == "clear" { guard.rejected = None; }
        else if id == "unknown" || fingerprint(id) { guard.rejected = Some(id.to_owned()); }
    }
}

fn apply_line(guard: &mut Inner, line: &str) {
    // Nothing may promote a stopping or finished session back to running.
    if guard.stop_requested || guard.exit_observed.is_some() || is_terminal(&guard.state) {
        return;
    }
    if line.contains("OK streaming established") {
        guard.state = "running".into();
        guard.message = "推屏已确认写帧".into();
    }
    if line.contains("OK sensor bridge started") {
        guard.bridge = "managed".into();
    }
    if line.contains("WARN sensor bridge missing") {
        guard.bridge = "missing".into();
    }
    if line.contains("WARN sensor bridge failed") {
        guard.bridge = "failed".into();
    }
    if line.contains("OK released interface 3") {
        guard.message = "推屏已停止并释放接口".into();
    }
}

impl Supervisor {
    pub fn new(root: &Path) -> Self {
        let paths = paths(root);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                state: "idle".into(),
                message: "尚未启动推屏".into(),
                bridge: "off".into(),
                lines: Vec::new(),
                stream: None,
                stop_requested: false,
                quitting: false,
                session: 0,
                written: None, rejected: None,
                #[cfg(feature = "sensor-review")]
                sensor_demand: None,
                readers: 0,
                reader_error: false,
                exit_observed: None,
                telemetry: paths.telemetry_dir.join("telemetry-session.json"),
                telemetry_started: false,
                binary: paths.binary,
            })),
            root: root.to_owned(),
            sensor: crate::sensor_review::Control::new(root),
        }
    }

    #[cfg(feature = "sensor-review")]
    pub fn sync_sensor(&self) {
        if let Some(demand) = self.live_sensor_demand() { self.sensor.reconcile(demand); }
    }

    #[cfg(feature = "sensor-review")]
    fn live_sensor_demand(&self) -> Option<bool> {
        let mut host = self.inner.lock().ok()?;
        if host.quitting { return None; }
        // Keep existing readings while a live stream is stopping or a new
        // candidate is being validated. A confirmed child exit releases demand.
        let live = host.stream.as_mut().is_some_and(|child| !matches!(child.try_wait(), Ok(Some(_))));
        Some(live && host.sensor_demand.unwrap_or(false))
    }

    pub fn preview_telemetry_path(&self) -> PathBuf {
        #[cfg(feature = "sensor-review")]
        return self.sensor.path().to_owned();
        #[cfg(not(feature = "sensor-review"))]
        {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.telemetry_started {
            inner.telemetry.clone()
        } else {
            self.root.join("data").join("telemetry.json")
        }
        }
    }

    pub fn start(&self) -> Result<(), String> {
        self.start_mode(false)
    }

    pub fn start_applied(&self) -> Result<(), String> {
        self.start_mode(true)
    }

    pub fn start_rate(&self, rate:u8)->Result<(),String>{
        if !matches!(rate,4|6|8){return Err("推屏帧率仅支持 4、6、8 fps".into());}
        self.start_with(false,|command|command.env("VALKYRIE_STREAM_FPS",rate.to_string()).spawn())
    }

    fn start_mode(&self, applied_only: bool) -> Result<(), String> {
        self.start_with(applied_only, |command| command.spawn())
    }

    fn start_with(
        &self,
        applied_only: bool,
        spawn: impl FnOnce(&mut Command) -> std::io::Result<Child>,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().map_err(|_| "内部状态不可用".to_string())?;
        if guard.quitting {
            return Err("应用正在退出，未启动推屏".into());
        }
        if guard.stop_requested || guard.state == "stopping" {
            return Err("推屏正在停止，请稍后再试".into());
        }
        if guard.readers > 0 {
            return Err("上一个会话的输出尚未读完，请稍后再试".into());
        }
        if let Some(child) = guard.stream.as_mut() {
            match child.try_wait() {
                // A live child keeps its slot: a second start must not replace it.
                Ok(None) => return Err("推屏已在运行".into()),
                // Only a confirmed exit frees the slot.
                Ok(Some(_)) => {
                    guard.stream = None;
                    guard.bridge = "exited-unknown".into();
                }
                Err(error) => return Err(format!("无法确认旧推屏进程状态: {error}")),
            }
        }
        if !guard.binary.is_file() {
            guard.state = "failed".into();
            guard.message = format!("找不到推屏程序 {}", guard.binary.display());
            return Err(guard.message.clone());
        }

        #[cfg(not(feature = "sensor-review"))]
        let telemetry = session_telemetry(&self.root.join("data"), guard.session + 1);
        #[cfg(not(feature = "sensor-review"))]
        {
        if let Some(parent) = telemetry.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::remove_file(&telemetry);
        }
        #[cfg(feature = "sensor-review")]
        let telemetry = self.sensor.path().to_owned();
        guard.session += 1;
        guard.written = None;
        guard.rejected = None;
        #[cfg(feature = "sensor-review")]
        { guard.sensor_demand = None; }
        let session = guard.session;
        guard.readers = 0;
        guard.reader_error = false;
        guard.exit_observed = None;
        guard.bridge = "unconfirmed".into();
        guard.lines.clear();

        let mut command = Command::new(&guard.binary);
        command
            .arg(if applied_only { "run-applied" } else { "run" })
            .env("VALKYRIE_STREAM_FPS","4")
            .env("VALKYRIE_STDIN_CONTROL", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(feature = "sensor-review")]
        command.env("VALKYRIE_SENSOR_SESSION", &telemetry).env_remove("VALKYRIE_TELEMETRY");
        #[cfg(not(feature = "sensor-review"))]
        command.env("VALKYRIE_TELEMETRY", &telemetry).env_remove("VALKYRIE_SENSOR_SESSION");
        if crate::telemetry::CORE_NO_BRIDGE || cfg!(feature = "sensor-review") {
            command.env_remove("VALKYRIE_MANAGE_BRIDGE");
        } else {
            command.env("VALKYRIE_MANAGE_BRIDGE", "1");
        }
        #[cfg(windows)]
        command.creation_flags(DETACHED_PROCESS);
        let mut child = match spawn(&mut command) {
            Ok(child) => child,
            Err(error) => {
                guard.state = "failed".into();
                guard.message = format!("无法启动推屏程序: {error}");
                return Err(guard.message.clone());
            }
        };
        if let Some(stdout) = child.stdout.take() {
            guard.readers += 1;
            spawn_reader(Arc::clone(&self.inner), session, stdout, true);
        }
        if let Some(stderr) = child.stderr.take() {
            guard.readers += 1;
            spawn_reader(Arc::clone(&self.inner), session, stderr, false);
        }
        guard.state = "starting".into();
        guard.message = "已请求启动，等待首帧确认".into();
        guard.stream = Some(child);
        guard.telemetry = telemetry;
        guard.telemetry_started = true;
        Ok(())
    }

    /// Prevent a concurrent tray start between confirmed stop and application exit.
    pub fn prepare_to_quit(&self) -> Result<(), String> {
        self.prepare_to_quit_with_timeout(STOP_TIMEOUT)
    }

    fn prepare_to_quit_with_timeout(&self, timeout: Duration) -> Result<(), String> {
        {
            let mut guard = self.inner.lock().map_err(|_| "内部状态不可用".to_string())?;
            if guard.quitting {
                return Err("应用正在退出，请稍后再试".into());
            }
            guard.quitting = true;
        }
        let result = self.stop_with_timeout(timeout);
        if result.is_err() {
            self.inner.lock().map_err(|_| "内部状态不可用".to_string())?.quitting = false;
        }
        result
    }

    pub fn stop(&self) -> Result<(), String> {
        self.stop_with_timeout(STOP_TIMEOUT)
    }

    fn stop_with_timeout(&self, timeout: Duration) -> Result<(), String> {
        // Take only the stdin handle; the child keeps its slot so a concurrent
        // start cannot claim the same slot while the stop is in flight.
        let mut pipe_note = None;
        let session;
        {
            let mut guard = self.inner.lock().map_err(|_| "内部状态不可用".to_string())?;
            session = guard.session;
            if guard.stop_requested {
                return Err("推屏正在停止".into());
            }
            if guard.stream.is_none() {
                guard.state = "idle".into();
                guard.message = "推屏未在运行".into();
                return Ok(());
            }
            guard.stop_requested = true;
            guard.state = "stopping".into();
            guard.message = "正在停止推屏…".into();
            if let Some(child) = guard.stream.as_mut() {
                if let Some(mut stdin) = child.stdin.take() {
                    if let Err(error) = stdin.write_all(b"stop\n").and_then(|_| stdin.flush()) {
                        pipe_note = Some(format!("WARN 无法写入停止指令: {error}"));
                    }
                }
            }
        }

        let deadline = Instant::now() + timeout;
        let mut exit = None;
        let mut drained = false;
        let mut guard_exit = None;
        let mut query_note = None;
        loop {
            if Instant::now() >= deadline {
                break;
            }
            let outcome = {
                let mut guard = self.inner.lock().map_err(|_| "内部状态不可用".to_string())?;
                let status = match guard.stream.as_mut() {
                    Some(child) => match child.try_wait() {
                        Ok(Some(status)) => Some(Ok(status)),
                        Ok(None) => None,
                        Err(error) => Some(Err(error.to_string())),
                    },
                    None => None,
                };
                let drained = guard.readers == 0;
                (status, drained)
            };
            match outcome {
                (Some(Err(error)), _) => {
                    query_note = Some(format!("WARN 查询推屏状态失败: {error}"));
                    break;
                }
                (Some(Ok(status)), true) => {
                    exit = Some(status);
                    drained = true;
                    guard_exit = Some(status.success());
                    break;
                }
                (Some(Ok(status)), false) => {
                    // Exit seen but output still arriving: remember it and keep
                    // waiting so the settlement cannot miss the release line.
                    exit = Some(status);
                    std::thread::sleep(Duration::from_millis(60));
                }
                (None, _) => std::thread::sleep(Duration::from_millis(150)),
            }
        }

        let mut guard = self.inner.lock().map_err(|_| "内部状态不可用".to_string())?;
        if guard.session != session {
            // A newer session replaced this one while we waited; leave its
            // state and child untouched.
            return Ok(());
        }
        guard.stop_requested = false;
        for note in [pipe_note, query_note].into_iter().flatten() {
            guard.lines.push(note);
        }
        if let Some(ok) = guard_exit {
            guard.exit_observed = Some(ok);
        }
        let released = release_confirmed(&guard.lines);
        let exit_ok = exit.as_ref().map(std::process::ExitStatus::success);
        let drained_now = drained && guard.readers == 0;
        guard.settle(exit_ok, released, drained_now);
        match exit {
            // Only a confirmed exit frees the slot.
            Some(_) => {
                guard.stream = None;
                guard.bridge = "exited-unknown".into();
                Ok(())
            }
            // A live or unconfirmed child stays owned by this window. Do not
            // report success or allow the editor to exit while it may still run.
            None => Err(guard.message.clone()),
        }
    }

    pub fn status(&self) -> StreamStatus {
        let sensor = self.sensor.status();
        let mut guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut pid = None;
        let mut exited = None;
        let mut query_note = None;
        let settling = guard.stop_requested;
        let mut observed: Option<bool> = None;
        if let Some(child) = guard.stream.as_mut() {
            pid = Some(child.id());
            match child.try_wait() {
                // While the button stop settles, only that path takes the child.
                // Otherwise the exit is recorded even if output is still arriving.
                Ok(Some(status)) => {
                    observed = Some(status.success());
                    if !settling {
                        exited = Some(status);
                    }
                }
                Ok(None) => {}
                Err(error) => query_note = Some(format!("WARN 查询推屏状态失败: {error}")),
            }
        }
        let was_settling = guard.stop_requested;
        guard.observe_exit(observed);
        if let Some(note) = query_note {
            guard.lines.push(note);
        }
        if !was_settling && guard.exit_observed.is_some() {
            if guard.state == "exiting-output-pending" {
                // Held until drained; nothing else changes.
            } else {
                guard.stream = None;
                guard.bridge = "exited-unknown".into();
                if guard.state != "stopped" {
                    let diagnosis = guard
                        .lines
                        .iter()
                        .rev()
                        .find(|line| line.contains("HINT"))
                        .or_else(|| guard.lines.iter().rev().find(|line| line.contains("FAIL")))
                        .cloned()
                        .unwrap_or_default();
                    if !diagnosis.is_empty() {
                        guard.message = format!("{}：{diagnosis}", guard.message);
                    }
                }
                pid = None;
            }
        }

        let core = crate::telemetry::CORE_NO_BRIDGE;
        let (telemetry, telemetry_detail) = if sensor.available {
            (if sensor.phase == "live" { "fresh" } else { "no-data" }.into(), String::new())
        } else if core {
            ("no-data".into(), String::new())
        } else {
            inspect_telemetry(&guard.telemetry)
        };
        StreamStatus {
            state: guard.state.clone(),
            message: guard.message.clone(),
            pid,
            session: guard.session,
            written: guard.written.clone(),
            rejected: guard.rejected.clone(),
            bridge: if core { "not-bundled".into() } else if sensor.available { "local-optional".into() } else { guard.bridge.clone() },
            sensor,
            telemetry,
            telemetry_detail,
            telemetry_path: if core { String::new() } else { guard.telemetry.display().to_string() },
            binary: guard.binary.display().to_string(),
            lines: guard.lines.clone(),
        }
    }
}

/// A release counts only when the library reported success and no failure line
/// was printed for it.
fn release_confirmed(lines: &[String]) -> bool {
    let latest=lines.iter().rev().take_while(|s|!s.starts_with("HUD_RECONNECT ")).collect::<Vec<_>>();
    latest.iter().any(|line|line.contains("OK released interface 3")||line.as_str()=="HUD_WAIT_CANCELLED_RELEASED")
        && !latest.iter().any(|line|line.contains("FAIL release interface 3"))
}

impl Inner {
    /// Record an observed exit and decide who may settle. A pending button stop
    /// owns settlement and the child handle, so a status poll may only record
    /// the exit and must never clear the handle or announce a verdict.
    fn observe_exit(&mut self, observed: Option<bool>) {
        if let Some(ok) = observed {
            self.exit_observed = Some(ok);
        }
        if self.stop_requested {
            if self.exit_observed.is_some() && !is_terminal(&self.state) {
                self.state = "stopping".into();
                self.message = "正在停止推屏…".into();
            }
            return;
        }
        if self.exit_observed.is_some() {
            self.react_to_exit();
        }
    }

    /// React to a known exit: hold at `exiting-output-pending` until the
    /// session's output is drained, then settle through the shared path.
    fn react_to_exit(&mut self) {
        let Some(ok) = self.exit_observed else {
            return;
        };
        if self.readers > 0 && !self.reader_error {
            self.state = "exiting-output-pending".into();
            self.message = "推屏已退出，正在等待输出读完".into();
            return;
        }
        let released = release_confirmed(&self.lines);
        self.settle(Some(ok), released, true);
    }

    /// The single settlement path shared by the button stop and a natural exit.
    fn settle(&mut self, exit_ok: Option<bool>, released: bool, drained: bool) {
        let drained = drained && !self.reader_error;
        let (state, message) = settlement(exit_ok, released, drained);
        self.state = state.into();
        self.message = message.into();
    }
}

/// Pure settlement decision so it can be tested without a real process.
fn settlement(
    exit_ok: Option<bool>,
    released: bool,
    drained: bool,
) -> (&'static str, &'static str) {
    match exit_ok {
        Some(true) if released && drained => ("stopped", "推屏已停止并释放接口"),
        // Exit seen, but the session's output is not fully read yet.
        Some(true) if !drained => (
            "stopped-unconfirmed",
            "推屏已退出，但输出尚未读完或读取失败；结果未确认",
        ),
        Some(_) => (
            "stopped-error",
            "推屏进程已退出但未确认释放（退出码或释放结果不为成功）",
        ),
        None => (
            "stop-timeout",
            "推屏未在超时内退出，仍在运行；请查看日志",
        ),
    }
}

/// Freshness and missing fields come from the project's typed telemetry reader,
/// so an arbitrary non-null value or a future timestamp cannot look healthy.
fn inspect_telemetry(path: &Path) -> (String, String) {
    if !path.is_file() {
        return ("no-data".into(), "本次会话没有遥测文件".into());
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => return ("bad".into(), format!("无法读取遥测: {error}")),
    };
    // One typed read: the same snapshot decides values and freshness.
    let values: crate::telemetry::Snapshot = match serde_json::from_str(&text) {
        Ok(values) => values,
        Err(error) => return ("bad".into(), format!("遥测不可解析: {error}")),
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let missing: Vec<&str> = [
        ("cpu_temp", values.cpu_temp.is_none()),
        ("gpu_temp", values.gpu_temp.is_none()),
        ("mem_percent", values.mem_percent.is_none()),
    ]
    .into_iter()
    .filter_map(|(name, absent)| absent.then_some(name))
    .collect();
    let missing_note = if missing.is_empty() {
        String::new()
    } else {
        format!("缺失 {}", missing.join(", "))
    };
    let present = [
        values.cpu_temp,
        values.gpu_temp,
        values.mem_percent,
        values.cpu_load,
        values.gpu_load,
    ]
    .into_iter()
    .flatten()
    .count();
    if present == 0 {
        return ("bad".into(), "遥测无有效数值字段".into());
    }
    // The bridge omits the stamp sometimes; a supervised session must not
    // treat that as fresh. (The plain CLI keeps its arrival-time behaviour.)
    let Some(stamp) = values.timestamp_ms else {
        return (
            "unstamped".into(),
            format!("{missing_note}；缺少 timestamp_ms，新鲜度无法判定"),
        );
    };
    if stamp == 0 || stamp > now_ms {
        return (
            "invalid-time".into(),
            format!("{missing_note}；时间戳无效（{stamp}）"),
        );
    }
    if now_ms.saturating_sub(stamp) > crate::telemetry::STALE_AFTER.as_millis() as u64 {
        return ("stale".into(), format!("{missing_note}；数据已过期"));
    }
    if missing.is_empty() {
        ("ok".into(), "读数完整".into())
    } else {
        ("partial".into(), missing_note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(state: &str, stop_requested: bool) -> Inner {
        Inner {
            state: state.into(),
            message: String::new(),
            bridge: "off".into(),
            lines: Vec::new(),
            stream: None,
            stop_requested,
            quitting: false,
            session: 1,
            written: None, rejected: None,
            #[cfg(feature = "sensor-review")]
            sensor_demand: None,
            readers: 0,
            reader_error: false,
            exit_observed: None,
            telemetry: PathBuf::from("unused.json"),
            telemetry_started: false,
            binary: PathBuf::from("unused.exe"),
        }
    }

    #[test]
    fn recovery_drops_stale_receipts_and_needs_new_release(){
        let mut guard=machine("running",false);
        guard.written=Some("default".into());
        apply_receipt(&mut guard,1,"HUD_RECONNECT 1");
        assert!(guard.written.is_none());
        assert_eq!(guard.state,"starting");
        assert!(!release_confirmed(&["OK released interface 3".into(),"HUD_RECONNECT 1".into()]));
        apply_line(&mut guard,"OK streaming established frame=1");
        assert_eq!(guard.state,"running");
    }

    #[test]
    fn only_current_session_receipts_confirm_frames_and_rejections_do_not_overwrite_last_good() {
        let mut g = machine("running", false);
        apply_receipt(&mut g, 0, "HUD_SCENE_WRITTEN 0000000000000000");
        assert!(g.written.is_none());
        apply_receipt(&mut g, 1, "log HUD_SCENE_WRITTEN 0000000000000000");
        assert!(g.written.is_none());
        apply_receipt(&mut g, 1, "HUD_SCENE_WRITTEN 000000000000000a");
        apply_receipt(&mut g, 1, "HUD_SCENE_REJECTED 000000000000000b");
        assert_eq!(g.rejected.as_deref(),Some("000000000000000b"));
        assert_eq!(g.written.as_deref(),Some("000000000000000a"));
        apply_receipt(&mut g, 1, "HUD_SCENE_REJECTED clear");
        assert!(g.rejected.is_none());
        g.stop_requested=true;
        apply_receipt(&mut g, 1, "HUD_SCENE_WRITTEN default");
        assert_eq!(g.written.as_deref(),Some("000000000000000a"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vh-stream-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(windows)]
    fn fake_child(script: &str) -> std::io::Result<Child> {
        Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            // Windows PowerShell 5.1 is a console-host fixture, not our Rust CLI.
            .creation_flags(0x0800_0000)
            .spawn()
    }

    #[cfg(all(windows, feature = "sensor-review"))]
    #[test]
    fn managed_stdout_holds_needed_bridge_on_rejected_scene_then_releases_on_written_static() {
        let root = temp_dir("bridge-demand");
        let supervisor = Supervisor::new(&root);
        let placeholder = root.join("runtime/sensor-review/valkyrie-sensor-bridge.exe");
        std::fs::create_dir_all(placeholder.parent().unwrap()).unwrap();
        std::fs::write(placeholder, b"never executed; pure simulated bridge").unwrap();
        supervisor.inner.lock().unwrap().binary = std::env::current_exe().unwrap();
        supervisor.start_with(false, |_| fake_child(concat!(
            "Write-Output 'HUD_SCENE_WRITTEN 000000000000000a'; ",
            "Write-Output 'HUD_SENSOR_DEMAND 000000000000000a lhm'; ",
            "Write-Output 'HUD_SCENE_REJECTED 000000000000000b'; ",
            "Write-Output 'HUD_SENSOR_DEMAND 000000000000000b none'; ",
            "$null=[Console]::ReadLine(); ",
            "Write-Output 'HUD_SCENE_WRITTEN 000000000000000c'; ",
            "Write-Output 'HUD_SENSOR_DEMAND 000000000000000c none'; ",
            "$null=[Console]::ReadLine(); ",
            "Write-Output 'OK released interface 3 and closed the handle'"
        ))).unwrap();
        let until = |written, required| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = supervisor.status();
                if status.written.as_deref() == Some(written) && supervisor.live_sensor_demand() == Some(required) {
                    return status;
                }
                assert!(Instant::now() < deadline, "{:?}", status.lines);
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let a = until("000000000000000a", true);
        supervisor.sensor.reconcile_using(true, |_, _| fake_child("$null=[Console]::ReadLine()"));
        assert!(supervisor.sensor.status().running);
        {
            let mut guard = supervisor.inner.lock().unwrap();
            assert_eq!(guard.rejected.as_deref(), Some("000000000000000b"));
            writeln!(guard.stream.as_mut().unwrap().stdin.as_mut().unwrap(), "apply-static").unwrap();
        }
        let c = until("000000000000000c", false);
        supervisor.sync_sensor();
        assert!(!supervisor.sensor.status().running);
        assert_eq!(a.pid, c.pid);
        supervisor.stop().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn managed_recovery_wait_rechecks_receipts_and_honors_stop() {
        for cancel in [true, false] {
            let root = temp_dir("retry");
            let supervisor = Supervisor::new(&root);
            supervisor.inner.lock().unwrap().binary = std::env::current_exe().unwrap();
            supervisor.start_with(false, |_| fake_child(concat!(
                "Write-Output 'HUD_SCENE_WRITTEN default'; ",
                "Write-Output 'OK streaming established frame=1'; ",
                "Write-Output 'OK released interface 3 and closed the handle'; ",
                "Write-Output 'HUD_RECONNECT 1'; ",
                "if ([Console]::ReadLine() -eq 'resume') { ",
                "Write-Output 'HUD_SCENE_WRITTEN personal'; ",
                "Write-Output 'OK streaming established frame=1'; ",
                "$null=[Console]::ReadLine(); ",
                "Write-Output 'OK released interface 3 and closed the handle' ",
                "} else { Write-Output 'HUD_WAIT_CANCELLED_RELEASED' }"
            ))).unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                let status = supervisor.status();
                if status.lines.iter().any(|line| line == "HUD_RECONNECT 1") {
                    assert_eq!(status.state, "starting");
                    assert!(status.written.is_none());
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            if !cancel {
                {
                    let mut guard = supervisor.inner.lock().unwrap();
                    writeln!(guard.stream.as_mut().unwrap().stdin.as_mut().unwrap(), "resume").unwrap();
                }
                loop {
                    let status = supervisor.status();
                    if status.state == "running" {
                        assert_eq!(status.written.as_deref(), Some("personal"));
                        break;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            supervisor.stop().unwrap();
            assert_eq!(supervisor.status().state, "stopped");
        }
    }

    #[cfg(windows)]
    #[test]
    fn unresponsive_stream_blocks_quit_and_remains_supervised() {
        let root = temp_dir("quit-timeout");
        let supervisor = Supervisor::new(&root);
        let child = fake_child("Start-Sleep -Seconds 30").unwrap();
        let pid = child.id();
        supervisor.inner.lock().unwrap().stream = Some(child);
        let timeout = Duration::from_millis(20);
        let result = supervisor.prepare_to_quit_with_timeout(timeout);
        let status = supervisor.status();
        let mut child = {
            let mut inner = supervisor.inner.lock().unwrap();
            assert!(!inner.quitting, "the tray may retry quit");
            inner.stream.take().expect("timed-out child is still owned")
        };
        // This test's disposable child has no USB handle or bridge.
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(result.is_err(), "must not claim a stopped stream");
        assert_eq!(status.state, "stop-timeout");
        assert_eq!(status.pid, Some(pid));
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(all(windows, not(feature = "sensor-review")))]
    #[test]
    fn shared_start_path_publishes_the_session_to_preview_and_clean_quit_waits() {
        let root = temp_dir("preview-session");
        let supervisor = Supervisor::new(&root);
        supervisor.inner.lock().unwrap().binary = std::env::current_exe().unwrap();
        assert_eq!(supervisor.preview_telemetry_path(), root.join("data/telemetry.json"));
        let mut telemetry_path = None;
        // Tray and main-window "Start" both use this start path.
        supervisor.start_with(false, |command| {
            assert_eq!(command.get_args().next().unwrap(), "run");
            let manage = command.get_envs().find(|(key, _)| *key == "VALKYRIE_MANAGE_BRIDGE")
                .and_then(|(_, value)| value).and_then(|value| value.to_str());
            assert_eq!(manage, if crate::telemetry::CORE_NO_BRIDGE { None } else { Some("1") });
            let path = command.get_envs().find(|(key, _)| *key == "VALKYRIE_TELEMETRY")
                .and_then(|(_, path)| path).map(PathBuf::from).unwrap();
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
            std::fs::write(&path, format!(r#"{{"timestamp_ms":{now},"cpu_temp":42}}"#))?;
            telemetry_path = Some(path);
            fake_child("if ([Console]::ReadLine() -ne 'stop') { exit 2 }; Write-Output 'OK released interface 3 and closed the handle'")
        }).unwrap();
        let path = supervisor.preview_telemetry_path();
        assert_eq!(Some(path.clone()), telemetry_path);
        let sample = crate::telemetry::TelemetrySource::for_application(&path).poll();
        let status = supervisor.status();
        if crate::telemetry::CORE_NO_BRIDGE {
            assert_eq!(sample.values.cpu_temp, None);
            assert!(!sample.online);
            assert_eq!(status.bridge, "not-bundled");
            assert_eq!(status.telemetry, "no-data");
            assert!(status.telemetry_path.is_empty());
        } else {
            assert_eq!(sample.values.cpu_temp, Some(42.0));
            assert_eq!(status.telemetry_path, path.display().to_string());
        }
        supervisor.prepare_to_quit().unwrap();
        assert_eq!(supervisor.status().state, "stopped");
        assert!(supervisor.status().pid.is_none());
        assert!(supervisor.start_with(false, |_| panic!("must not spawn after quit")).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn settlement_only_reports_clean_stop_for_success_and_release() {
        assert_eq!(settlement(Some(true), true, true).0, "stopped");
        assert_eq!(settlement(Some(true), true, false).0, "stopped-unconfirmed");
        assert_eq!(settlement(Some(true), false, true).0, "stopped-error");
        assert_eq!(settlement(Some(false), true, true).0, "stopped-error");
        assert_eq!(settlement(None, true, true).0, "stop-timeout");
    }

    #[test]
    fn release_needs_library_success_and_no_failure_line() {
        let ok = vec!["OK released interface 3 and closed the handle".to_string()];
        assert!(release_confirmed(&ok));
        let failed = vec![
            "OK released interface 3 and closed the handle".to_string(),
            "FAIL release interface 3: usb_release_interface(3) returned -5".to_string(),
        ];
        assert!(!release_confirmed(&failed));
        assert!(!release_confirmed(&[]));
    }

    #[test]
    fn terminal_and_stopping_states_ignore_promotion_lines() {
        assert!(is_terminal("stopping"));
        assert!(is_terminal("stopped"));
        assert!(!is_terminal("running"));
        let mut stopping = machine("stopping", true);
        apply_line(&mut stopping, "OK streaming established frame=3");
        assert_eq!(stopping.state, "stopping");
        let mut finished = machine("stopped", false);
        apply_line(&mut finished, "OK streaming established frame=9");
        assert_eq!(finished.state, "stopped");
        // apply_line only classifies; the reader appends exactly once, so a
        // guarded line must not appear twice in the panel log.
        assert!(finished.lines.is_empty());
        let mut running = machine("starting", false);
        apply_line(&mut running, "OK streaming established frame=1");
        assert_eq!(running.state, "running");
    }

    #[test]
    fn start_is_refused_while_a_stop_is_settling() {
        let dir = temp_dir("start");
        let supervisor = Supervisor::new(&dir);
        {
            let mut guard = supervisor.inner.lock().unwrap();
            guard.stop_requested = true;
            guard.state = "stopping".into();
        }
        assert!(supervisor.start().is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn duplicate_stop_is_refused() {
        let dir = temp_dir("dupstop");
        let supervisor = Supervisor::new(&dir);
        {
            let mut guard = supervisor.inner.lock().unwrap();
            guard.stop_requested = true;
            guard.state = "stopping".into();
        }
        assert!(supervisor.stop().is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn telemetry_branches_are_distinguished() {
        let dir = temp_dir("tel");
        let path = dir.join("session.json");
        let (state, _) = inspect_telemetry(&path);
        assert_eq!(state, "no-data");

        std::fs::write(&path, b"not json").unwrap();
        let (state, detail) = inspect_telemetry(&path);
        assert_eq!(state, "bad", "{detail}");

        // Future timestamp must not look fresh.
        let future = (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64)
            + 60_000;
        std::fs::write(
            &path,
            format!(r#"{{"timestamp_ms":{future},"cpu_temp":50.0,"gpu_temp":40.0,"mem_percent":50.0}}"#),
        )
        .unwrap();
        let (state, detail) = inspect_telemetry(&path);
        assert_eq!(state, "invalid-time", "{detail}");

        // Old timestamp is stale as well.
        std::fs::write(
            &path,
            r#"{"timestamp_ms":1000000000000,"cpu_temp":50.0,"gpu_temp":40.0,"mem_percent":50.0}"#,
        )
        .unwrap();
        assert_eq!(inspect_telemetry(&path).0, "stale");

        // No timestamp under supervision is not fresh.
        std::fs::write(&path, r#"{"cpu_temp":50.0,"gpu_temp":40.0,"mem_percent":50.0}"#).unwrap();
        let (state, detail) = inspect_telemetry(&path);
        assert_eq!(state, "unstamped", "{detail}");

        // Zero timestamp is invalid.
        std::fs::write(
            &path,
            r#"{"timestamp_ms":0,"cpu_temp":50.0,"gpu_temp":40.0,"mem_percent":50.0}"#,
        )
        .unwrap();
        assert_eq!(inspect_telemetry(&path).0, "invalid-time");

        // Fresh but incomplete.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        std::fs::write(
            &path,
            format!(r#"{{"timestamp_ms":{now},"gpu_temp":40.0,"mem_percent":50.0}}"#),
        )
        .unwrap();
        let (state, detail) = inspect_telemetry(&path);
        assert_eq!(state, "partial", "{detail}");
        assert!(detail.contains("cpu_temp"), "{detail}");

        // Fresh and complete.
        std::fs::write(
            &path,
            format!(r#"{{"timestamp_ms":{now},"cpu_temp":50.0,"gpu_temp":40.0,"mem_percent":50.0}}"#),
        )
        .unwrap();
        assert_eq!(inspect_telemetry(&path).0, "ok");
        std::fs::remove_dir_all(dir).ok();
    }

    struct ScriptedReader {
        chunks: Vec<Vec<u8>>,
        fail_after: Option<usize>,
        reads: usize,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(limit) = self.fail_after {
                if self.reads >= limit {
                    return Err(std::io::Error::new(std::io::ErrorKind::Other, "pipe fault"));
                }
            }
            if self.chunks.is_empty() {
                return Ok(0);
            }
            let chunk = self.chunks.remove(0);
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            self.reads += 1;
            Ok(n)
        }
    }

    fn wait_until_idle(inner: &Arc<Mutex<Inner>>, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            let guard = inner.lock().unwrap();
            if guard.readers == 0 {
                return true;
            }
            drop(guard);
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn readers_drain_before_a_stop_can_settle() {
        let mut machine = machine("stopping", true);
        machine.readers = 1;
        let inner = Arc::new(Mutex::new(machine));
        let reader = ScriptedReader {
            chunks: vec![b"OK released interface 3 and closed the handle\n".to_vec()],
            fail_after: None,
            reads: 0,
        };
        spawn_reader(Arc::clone(&inner), 1, reader, true);
        assert!(wait_until_idle(&inner, Duration::from_secs(3)));
        let guard = inner.lock().unwrap();
        assert_eq!(guard.readers, 0);
        assert!(!guard.reader_error);
        assert!(guard.lines.iter().any(|l| l.contains("OK released interface 3")));
        assert_eq!(guard.lines.len(), 1, "each line is appended exactly once");
    }

    #[test]
    fn read_failure_marks_session_and_blocks_clean_settlement() {
        let mut machine = machine("stopping", true);
        machine.readers = 1;
        let inner = Arc::new(Mutex::new(machine));
        let reader = ScriptedReader { chunks: Vec::new(), fail_after: Some(0), reads: 0 };
        spawn_reader(Arc::clone(&inner), 1, reader, true);
        assert!(wait_until_idle(&inner, Duration::from_secs(3)));
        let guard = inner.lock().unwrap();
        assert!(guard.reader_error, "a read fault must not look like clean EOF");
        // A faulted session can never settle as a clean stop.
        assert_eq!(settlement(Some(true), true, guard.readers == 0 && !guard.reader_error).0, "stopped-unconfirmed");
    }

    #[test]
    fn settle_order_requires_exit_then_drain_then_release() {
        // Exit observed first: not a verdict yet.
        let mut m = machine("running", true);
        m.settle(Some(true), false, false);
        assert_eq!(m.state, "stopped-unconfirmed");
        // Drained but the release line never arrived: an error, not success.
        let mut m = machine("running", true);
        m.settle(Some(true), false, true);
        assert_eq!(m.state, "stopped-error");
        // Draining finished with the release line: the only clean case.
        let mut m = machine("running", true);
        m.lines
            .push("OK released interface 3 and closed the handle".into());
        m.settle(Some(true), release_confirmed(&m.lines), true);
        assert_eq!(m.state, "stopped");
        // Read fault can never settle clean even with everything else right.
        let mut m = machine("running", true);
        m.reader_error = true;
        m.lines
            .push("OK released interface 3 and closed the handle".into());
        m.settle(Some(true), release_confirmed(&m.lines), true);
        assert_eq!(m.state, "stopped-unconfirmed");
        // Unknown exit after the wait budget: still running, not settled.
        let mut m = machine("stopping", true);
        m.settle(None, false, true);
        assert_eq!(m.state, "stop-timeout");
    }

    #[test]
    fn late_promotion_cannot_change_a_settled_state() {
        let mut m = machine("stopped", false);
        apply_line(&mut m, "OK streaming established frame=7");
        assert_eq!(m.state, "stopped");
    }

    #[test]
    fn known_exit_is_held_until_output_drains_and_cannot_be_promoted() {
        let mut m = machine("running", false);
        m.exit_observed = Some(true);
        m.readers = 2;
        m.react_to_exit();
        assert_eq!(m.state, "exiting-output-pending");
        // A late startup marker must not turn a pending exit back into running.
        apply_line(&mut m, "OK streaming established frame=5");
        assert_eq!(m.state, "exiting-output-pending");
        // Draining finishes without the release line: an error, not success.
        m.readers = 0;
        m.react_to_exit();
        assert_eq!(m.state, "stopped-error");
        // With the release line and a clean exit: success.
        let mut m = machine("running", false);
        m.exit_observed = Some(true);
        m.readers = 0;
        m.lines
            .push("OK released interface 3 and closed the handle".into());
        m.react_to_exit();
        assert_eq!(m.state, "stopped");
        // A read fault keeps it unconfirmed even with the release line.
        let mut m = machine("running", false);
        m.exit_observed = Some(true);
        m.reader_error = true;
        m.readers = 1;
        m.lines
            .push("OK released interface 3 and closed the handle".into());
        m.react_to_exit();
        assert_eq!(m.state, "stopped-unconfirmed");
    }

    #[test]
    fn status_poll_cannot_take_a_pending_stop_settlement() {
        // The button stop owns settlement; a poll may record the exit only.
        let mut m = machine("stopping", true);
        m.observe_exit(Some(true));
        assert_eq!(m.exit_observed, Some(true));
        assert_eq!(m.state, "stopping");
        assert_ne!(m.state, "exiting-output-pending");
        assert_ne!(m.state, "stopped");
        // A late startup marker must not resurrect it.
        apply_line(&mut m, "OK streaming established frame=4");
        assert_eq!(m.state, "stopping");
        // Once the stop finishes it settles; the poll's record is reused.
        m.stop_requested = false;
        m.readers = 0;
        m.lines
            .push("OK released interface 3 and closed the handle".into());
        m.observe_exit(None);
        assert_eq!(m.state, "stopped");
    }

    #[test]
    fn natural_exit_without_a_stop_is_settled_by_the_poll() {
        let mut m = machine("running", false);
        m.readers = 2;
        m.observe_exit(Some(true));
        assert_eq!(m.state, "exiting-output-pending");
        m.readers = 0;
        m.observe_exit(None);
        assert_eq!(m.state, "stopped-error");
    }
}
