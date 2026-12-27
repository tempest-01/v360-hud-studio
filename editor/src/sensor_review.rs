//! Own only the new helper started by this editor, never legacy or system processes.
use serde::Serialize;
use std::path::Path;
#[cfg(feature = "sensor-review")]
use std::{fs, path::PathBuf, process::{Child, Command, Stdio}, sync::Mutex,
          time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
#[cfg(all(windows, feature = "sensor-review"))]
use std::os::windows::process::CommandExt;

#[derive(Clone, Serialize)]
pub struct Status {
    pub available: bool,
    pub bridge_elevated: bool,
    pub phase: &'static str,
    pub message: String,
    pub running: bool,
    // No raw values, sensor names, or unrelated device information leave the bridge status.
    pub sampled: Option<Vec<&'static str>>,
    pub mode: &'static str,
}

pub struct Control {
    #[cfg(feature = "sensor-review")] path: PathBuf,
    #[cfg(feature = "sensor-review")] helper: PathBuf,
    #[cfg(feature = "sensor-review")] inner: Mutex<Session>,
}

#[cfg(feature = "sensor-review")]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
enum Mode { #[default] Auto, Manual, Paused }

#[cfg(feature = "sensor-review")]
impl Mode {
    fn label(self) -> &'static str {
        match self { Self::Auto => "auto", Self::Manual => "manual", Self::Paused => "paused" }
    }
    fn wants(self, screen: bool, diagnostic: bool) -> bool {
        match self { Self::Auto => screen || diagnostic, Self::Manual => true, Self::Paused => false }
    }
}

#[cfg(feature="sensor-review")]
enum Sampler {
    Normal(Child),
    #[cfg(windows)] Elevated(crate::elevated_bridge::Elevated),
}
#[cfg(feature="sensor-review")]
impl Sampler {
    fn try_wait(&mut self)->std::io::Result<Option<std::process::ExitStatus>> {match self {
       Self::Normal(c)=>c.try_wait(), #[cfg(windows)] Self::Elevated(c)=>c.try_wait()
    }}
    fn stop(&mut self)->std::io::Result<()> {match self {
       Self::Normal(c)=>stop_owned(c), #[cfg(windows)] Self::Elevated(c)=>c.stop()
    }}
    #[cfg(test)] fn id(&self)->u32{match self{
       Self::Normal(c)=>c.id(), #[cfg(windows)] Self::Elevated(c)=>c.id()
    }}
}
#[cfg(feature = "sensor-review")]
#[derive(Default)]
struct Session {
    child: Option<Sampler>,
    generation: u64,
    requesting: bool,
    started: Option<Instant>,
    failure: Option<String>,
    shutting_down: bool,
    mode: Mode,
    diagnostic: bool,
    attempted: bool,
}

impl Control {
    pub fn new(_root: &Path) -> Self {
        Self {
            #[cfg(feature = "sensor-review")]
            path: _root.join("data").join(format!("sensor-session-{}-{}", std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos())).join("telemetry.json"),
            #[cfg(feature = "sensor-review")]
            helper: _root.join("runtime/sensor-review/valkyrie-sensor-bridge.exe"),
            #[cfg(feature = "sensor-review")]
            inner: Mutex::new(Session::default()),
        }
    }

    #[cfg(feature = "sensor-review")]
    pub fn path(&self) -> &Path { &self.path }

    pub fn status(&self) -> Status {
        #[cfg(not(feature = "sensor-review"))]
        return Status { available: false, bridge_elevated: false, phase: "unavailable", message: String::new(), running: false, sampled: None, mode: "unavailable" };
        #[cfg(feature = "sensor-review")]
        {
            let mut session = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.observe(&mut session);
            let running = session.child.is_some();
            #[cfg(windows)] let bridge_elevated = matches!(session.child,Some(Sampler::Elevated(_)));
            #[cfg(not(windows))] let bridge_elevated = false;
            if let Some(error) = &session.failure {
                return Status { available: true, bridge_elevated, phase: "failed", message: error.clone(), running, sampled: None, mode: session.mode.label() };
            }
            let (phase, message, sampled) = if running {
                use crate::telemetry::ReviewReading::*;
                match crate::telemetry::read_review_snapshot(&self.path) {
                    Fresh(s) => {
                        let fields = crate::telemetry::review_fields(&s);
                        if fields.is_empty() { ("empty", "正在采样，常用项目暂无读数；可查看全部传感器", Some(fields)) }
                        else { ("live", "采样正常", Some(fields)) }
                    }
                    Missing if session.started.is_some_and(|s| s.elapsed() < Duration::from_secs(5)) =>
                        ("waiting", "已启动采样，等待第一份数据", None),
                    Missing | Stale => ("stale", "未收到新鲜快照，读数显示 N/A", None),
                    Invalid => ("invalid", "快照无效，读数显示 N/A", None),
                }
            } else {
                let message = if session.mode == Mode::Paused { "采样已手动暂停；不会自动重启" }
                    else { "当前不需要 LHM；需采样时自动启动" };
                ("stopped", message, None)
            };
            #[cfg(windows)]
            let message = if matches!(session.child,Some(Sampler::Elevated(_))) {format!("{message} · 仅采样桥已提权")}else{message.into()};
            Status { available: true, bridge_elevated, phase, message: message.into(), running, sampled, mode: session.mode.label() }
        }
    }

    #[cfg(feature = "sensor-review")]
    pub fn catalog(&self) -> Result<crate::telemetry::catalog::Catalog, &'static str> {
        use crate::telemetry::{ReviewReading, catalog};
        let mut session = self.inner.lock().map_err(|_| "unknown")?;
        self.observe(&mut session);
        if session.failure.is_some() { return Err("failed"); }
        if session.child.is_none() { return Err("stopped"); }
        let sample = match crate::telemetry::read_review_snapshot(&self.path) {
            ReviewReading::Fresh(s) => s,
            ReviewReading::Missing if session.started.is_some_and(|s| s.elapsed() < Duration::from_secs(5)) =>
                return Err("waiting"),
            ReviewReading::Stale | ReviewReading::Missing => return Err("stale"),
            ReviewReading::Invalid => return Err("invalid"),
        };
        match catalog::read(&self.path, sample.timestamp_ms.ok_or("invalid")?) {
            catalog::Status::Fresh(rows) => Ok(rows),
            catalog::Status::Missing => Err("missing"),
            catalog::Status::Invalid => Err("invalid"),
        }
    }

    pub fn start(&self) -> Result<(), String> {
        #[cfg(not(feature = "sensor-review"))]
        return Err("此档不支持启动新版传感器采样".into());
        #[cfg(feature = "sensor-review")]
        self.start_using(Self::spawn)
    }

    #[cfg(feature = "sensor-review")]
    fn spawn(helper: &Path, path: &Path) -> std::io::Result<Child> {
            let mut cmd = Command::new(helper);
            cmd.arg("--run-managed-sensors").arg(path).arg("1")
                .current_dir(helper.parent().expect("packaged helper directory"))
                .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            // All three standard handles are redirected; do not allocate a private conhost.
            cmd.creation_flags(0x0000_0008);
            cmd.spawn()
    }

    #[cfg(feature = "sensor-review")]
    fn start_using(&self, spawn: impl FnOnce(&Path, &Path) -> std::io::Result<Child>) -> Result<(), String> {
        let mut s = self.inner.lock().map_err(|_| "采样状态不可用")?;
        self.observe(&mut s);
        if s.shutting_down { return Err("应用正在退出".into()); }
        if s.child.is_some() && s.failure.is_some() { return Err("采样状态无法确认；请先停止".into()); }
        if s.child.is_some() && s.mode == Mode::Manual {
            return Err("采样已启动；请先停止".into());
        }
        s.generation = s.generation.wrapping_add(1);
        s.mode = Mode::Manual;
        s.attempted = true;
        if s.child.is_some() { return Ok(()); }
        self.start_locked(&mut s, spawn)
    }

    #[cfg(feature = "sensor-review")]
    fn start_locked(&self, s: &mut Session, spawn: impl FnOnce(&Path, &Path) -> std::io::Result<Child>) -> Result<(), String> {
        let configure = || -> std::io::Result<Child> {
            if !self.helper.is_file() {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "缺少此档自带的新桥；请完整解压"));
            }
            fs::create_dir_all(self.path.parent().expect("session directory"))?;
            self.invalidate()?;
            fs::write(crate::telemetry::review_gate(&self.path), b"enabled\n")?;
            match spawn(&self.helper, &self.path) {
                Ok(child) => Ok(child),
                Err(e) => { let _ = self.invalidate(); Err(e) }
            }
        };
        match configure() {
            Ok(child) => { s.child = Some(Sampler::Normal(child)); s.started = Some(Instant::now()); s.failure = None; Ok(()) }
            Err(error) => {
                let error = format!("无法启动采样：{error}");
                s.failure = Some(error.clone());
                Err(error)
            }
        }
    }

    #[cfg(all(windows,feature="sensor-review"))]
    pub fn elevate(&self) -> Result<String,String> {
        self.elevate_using(crate::elevated_bridge::Pending::request)
    }
    #[cfg(all(windows,feature="sensor-review"))]
    fn elevate_using(&self, request:impl FnOnce(&Path)->std::io::Result<crate::elevated_bridge::Pending>) -> Result<String,String> {
        let generation = {
            let mut s=self.inner.lock().map_err(|_|"采样状态不可用")?;
            self.observe(&mut s);
            if s.shutting_down || s.requesting {return Err("采样权限操作正在进行".into())}
            if matches!(s.child,Some(Sampler::Elevated(_))) {return Ok("本次采样桥已获得管理员权限".into())}
            s.requesting=true; s.generation
        };
        // Do not hold the stream/sensor status lock while UAC is on screen.
        let pending=request(&self.helper);
        let mut s=self.inner.lock().map_err(|_|"采样状态不可用")?;
        s.requesting=false;
        if s.generation!=generation || s.shutting_down {return Err("采样状态已变化，已放弃本次提权".into())}
        let pending=match pending {
            Ok(p)=>p,
            Err(e) if e.raw_os_error()==Some(1223)=>return Ok("已取消授权，原采样模式和推屏不变；不可读项显示 N/A。".into()),
            Err(e)=>return Err(format!("采样桥未获授权或连接失败，原采样模式不变：{e}")),
        };
        self.stop_locked(&mut s)?;
        let dir=self.path.parent().ok_or("缺少采样目录")?;
        fs::create_dir_all(dir).map_err(|e|e.to_string())?;
        fs::write(crate::telemetry::review_gate(&self.path),b"enabled\n").map_err(|e|e.to_string())?;
        match pending.receive(self.path.clone()){
            Ok(c)=>{s.child=Some(Sampler::Elevated(c));s.started=Some(Instant::now());s.mode=Mode::Manual;s.failure=None;s.attempted=true;
                Ok("已单独提升本次采样桥权限，正在等候实际读数。".into())}
            Err(e)=>{let _=self.invalidate();s.mode=Mode::Auto;s.attempted=false;Err(format!("无法接收增强采样，恢复普通按需模式：{e}"))}
        }
    }
    pub fn diagnostic(&self, _open: bool) {
        #[cfg(feature = "sensor-review")]
        if let Ok(mut s) = self.inner.lock() { s.diagnostic = _open; }
    }

    pub fn restore_automatic(&self) {
        #[cfg(feature = "sensor-review")]
        if let Ok(mut s) = self.inner.lock() {
            if s.shutting_down { return; }
            s.generation = s.generation.wrapping_add(1);
            s.mode = Mode::Auto;
            s.attempted = false;
            if s.child.is_none() { s.failure = None; }
        }
    }

    #[cfg(feature = "sensor-review")]
    pub fn reconcile(&self, screen: bool) {
        self.reconcile_using(screen, Self::spawn);
    }

    #[cfg(feature = "sensor-review")]
    pub(crate) fn reconcile_using(&self, screen: bool, spawn: impl FnOnce(&Path, &Path) -> std::io::Result<Child>) {
        let Ok(mut s) = self.inner.lock() else { return; };
        if s.shutting_down { return; }
        self.observe(&mut s);
        if s.mode.wants(screen, s.diagnostic) {
            if !s.attempted && s.child.is_none() {
                s.attempted = true;
                let _ = self.start_locked(&mut s, spawn);
            }
        } else {
            if s.attempted && s.mode == Mode::Auto && s.child.is_none() { s.failure = None; }
            s.attempted = false;
            if s.child.is_some() && s.failure.is_none() {
                let _ = self.stop_locked(&mut s);
            }
        }
    }

    pub fn stop(&self) -> Result<(), String> { self.stop_inner(false) }
    pub fn shutdown(&self) -> Result<(), String> { self.stop_inner(true) }

    fn stop_inner(&self, _quitting: bool) -> Result<(), String> {
        #[cfg(not(feature = "sensor-review"))]
        return Ok(());
        #[cfg(feature = "sensor-review")]
        {
            let mut s = self.inner.lock().map_err(|_| "采样状态不可用")?;
            s.generation = s.generation.wrapping_add(1);
            s.shutting_down |= _quitting;
            s.mode = Mode::Paused; // An explicit stop is never undone by the next scene or catalogue event.
            self.stop_locked(&mut s)
        }
    }

    #[cfg(feature = "sensor-review")]
    fn stop_locked(&self, s: &mut Session) -> Result<(), String> {
            let pre = self.invalidate();
            if let Some(child) = s.child.as_mut() {
                if let Err(error) = child.stop() {
                    let error = format!("无法确认采样进程已停止：{error}");
                    s.failure = Some(error.clone());
                    return Err(error);
                }
            }
            s.child = None;
            // The final write may have raced shutdown.
            let after = self.invalidate();
            s.failure = None;
            pre.and(after).map_err(|e| {
                let error = format!("采样已退出，但无法清理本轮快照：{e}");
                s.failure = Some(error.clone());
                error
            })
    }

    #[cfg(feature = "sensor-review")]
    fn observe(&self, s: &mut Session) {
        let Some(child) = s.child.as_mut() else { return; };
        match child.try_wait() {
            Ok(Some(exit)) => {
                let _ = self.invalidate();
                s.child = None;
                s.failure = Some(if exit.code() == Some(3) {
                    "传感器采样权限不足，未自动提权；读数显示 N/A".into()
                } else { format!("采样进程已退出（{}）；不影响推屏进程", exit.code().map_or_else(|| "未知".into(), |n| n.to_string())) });
            }
            Err(error) => {
                let _ = self.invalidate();
                s.failure = Some(format!("无法核实采样进程状态：{error}"));
            }
            Ok(None) => {}
        }
    }

    #[cfg(feature = "sensor-review")]
    fn invalidate(&self) -> std::io::Result<()> {
        let remove = |p: &Path| match fs::remove_file(p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
        let gate = remove(&crate::telemetry::review_gate(&self.path));
        let snapshot = remove(&self.path);
        let catalog = remove(&crate::telemetry::catalog::path_for(&self.path));
        gate.and(snapshot).and(catalog)
    }
}

#[cfg(feature = "sensor-review")]
impl Drop for Control {
    fn drop(&mut self) { let _ = self.shutdown(); }
}

#[cfg(feature = "sensor-review")]
fn stop_owned(child: &mut Child) -> std::io::Result<()> {
    drop(child.stdin.take()); // EOF is the managed protocol.
    let deadline = Instant::now() + Duration::from_millis(1800);
    let mut killed = false;
    loop {
        if child.try_wait()?.is_some() { return Ok(()); }
        if !killed && Instant::now() >= deadline {
            if let Err(e) = child.kill() {
                if child.try_wait()?.is_some() { return Ok(()); }
                return Err(e);
            }
            killed = true;
        } else if killed && Instant::now() >= deadline + Duration::from_secs(1) {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "helper shutdown timeout"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(all(test, feature = "sensor-review", windows))]
mod tests {
    use super::*;

    fn fixture(timestamp: u128) -> String {
        format!(r#"{{"timestamp_ms":{timestamp},"cpu_temp":42.25,"cpu_load":null,"cpu_name":"CPU fixture","gpu_temp":null,"gpu_load":null,"gpu_fan_rpm":null,"gpu_name":"","cpu_fan_rpm":null,"sys_fan_rpm":null,"pump_rpm":null,"mb_temp":null,"cpu_power":null,"gpu_power":null,"gpu_mem_used_mb":null,"gpu_mem_total_mb":null,"mem_used_mb":null,"mem_total_mb":null,"mem_percent":null}}"#)
    }

    fn catalog_fixture(timestamp: u128) -> String {
        serde_json::json!({"version":1, "timestamp_ms":timestamp as u64, "partial":false, "sensors":[{
            "id":crate::telemetry::catalog::fixture_id(), "hardware":"AMD 主板", "name":"Vcore",
            "kind":"Voltage", "value":1.125,
        }]}).to_string()
    }

    fn now() -> u128 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() }
    fn make_control() -> Control {
        let root = std::env::temp_dir().join(format!("vh-review-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let control = Control::new(&root);
        fs::create_dir_all(control.helper.parent().unwrap()).unwrap();
        fs::write(&control.helper, b"test placeholder; never executed").unwrap();
        control
    }
    fn wait_for(control: &Control, wanted: &str) {
        let end = Instant::now() + Duration::from_secs(6);
        loop {
            let status = control.status();
            if status.phase == wanted { return; }
            assert!(Instant::now() < end, "expected {wanted}; got {}: {}", status.phase, status.message);
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn test_child(path: &Path, mode: &str) -> std::io::Result<Child> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["--exact", "sensor_review::tests::simulated_child", "--ignored"])
            .env("VALKYRIE_TEST_SENSOR_PATH", path).env("VALKYRIE_TEST_SENSOR_MODE", mode)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(0x0800_0000);
        cmd.spawn()
    }

    #[test]
    #[ignore = "only the spawned test child may use the mock-sensor entry point"]
    fn simulated_child() {
        let Ok(mode) = std::env::var("VALKYRIE_TEST_SENSOR_MODE") else { return; };
        if mode == "denied" { std::process::exit(3); }
        let output = std::env::var_os("VALKYRIE_TEST_SENSOR_PATH").unwrap();
        if mode == "full" {
            let stamp = now();
            fs::write(crate::telemetry::catalog::path_for(Path::new(&output)), catalog_fixture(stamp)).unwrap();
            fs::write(output, fixture(stamp)).unwrap();
        }
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line).unwrap(); // EOF from parent stop.
    }

    #[test]
    fn denied_or_cancelled_prompt_keeps_the_same_live_normal_child() {
        let control = make_control();
        control.start_using(|_,p|test_child(p,"full")).unwrap();
        wait_for(&control,"live");
        let id=control.inner.lock().unwrap().child.as_ref().unwrap().id();
        assert!(control.elevate_using(|_|Err(std::io::Error::from_raw_os_error(1223))).unwrap().contains("取消"));
        assert!(control.elevate_using(|_|Err(std::io::Error::from_raw_os_error(5))).is_err());
        let status=control.status();
        assert_eq!(status.phase,"live"); assert!(!status.bridge_elevated);
        assert_eq!(id,control.inner.lock().unwrap().child.as_ref().unwrap().id());
        control.stop().unwrap();
    }

    #[test]
    fn opt_in_fresh_stale_invalid_and_stop_are_safe() {
        let control = make_control();
        assert!(!control.path().exists());
        assert_eq!(control.status().phase, "stopped");
        control.start_using(|_, p| test_child(p, "full")).unwrap();
        assert!(control.start_using(|_, _| panic!("duplicate spawn")).is_err());
        wait_for(&control, "live");
        let mut source = crate::telemetry::TelemetrySource::for_application(control.path());
        assert_eq!(source.poll().values.cpu_temp, Some(42.25));
        fs::write(control.path(), fixture(now() - 4_000)).unwrap();
        assert_eq!(control.status().phase, "stale");
        assert_eq!(source.poll().values.cpu_temp, None);
        fs::write(control.path(), r#"{"cpu_temp":88}"#).unwrap();
        assert_eq!(control.status().phase, "invalid");
        assert_eq!(source.poll().values.cpu_temp, None);
        fs::write(control.path(), fixture(now())).unwrap();
        control.stop().unwrap();
        assert!(control.inner.lock().unwrap().child.is_none());
        assert!(!control.path().exists());
        assert!(!crate::telemetry::review_gate(control.path()).exists());
        assert_eq!(source.poll().values.cpu_temp, None);
        assert_eq!(control.status().phase, "stopped");
    }

    #[test]
    fn extended_catalog_is_owned_versioned_and_cleared_without_touching_compact_readings() {
        use crate::telemetry::{TelemetrySource, catalog};
        let control = make_control();
        assert_eq!(control.catalog().unwrap_err(), "stopped");
        control.start_using(|_, p| test_child(p, "full")).unwrap();
        wait_for(&control, "live");
        let id = catalog::fixture_id();
        let mut reader = TelemetrySource::for_application(control.path());
        let catalog_path = catalog::path_for(control.path());
        let listed = control.catalog().unwrap();
        assert_eq!(listed.sensors[&id].value, Some(1.125));
        assert_eq!(reader.poll().values.catalog.unwrap().sensors[&id].value, Some(1.125));
        let old = listed.timestamp_ms as u128 - 5_000;
        fs::write(control.path(), fixture(old)).unwrap();
        assert_eq!(control.catalog().unwrap_err(), "stale");
        assert!(reader.poll().values.catalog.is_none());

        let new = now();
        fs::write(control.path(), fixture(new)).unwrap();
        fs::write(&catalog_path, catalog_fixture(new - 1)).unwrap();
        assert_eq!(control.catalog().unwrap_err(), "missing");
        let base = reader.poll().values;
        assert_eq!(base.cpu_temp, Some(42.25), "sidecar failure must not break the compact contract");
        assert!(base.catalog.is_none());

        fs::write(&catalog_path, vec![b' '; 2 * 1024 * 1024 + 1]).unwrap();
        assert_eq!(control.catalog().unwrap_err(), "invalid");
        fs::write(&catalog_path, catalog_fixture(new)).unwrap();
        assert!(reader.poll().values.catalog.is_some());
        control.shutdown().unwrap();
        assert!(!catalog_path.exists());
        assert_eq!(control.catalog().unwrap_err(), "stopped");
        assert!(reader.poll().values.catalog.is_none());
    }

    #[test]
    fn failed_start_and_permission_exit_never_become_live() {
        let control = make_control();
        assert!(control.start_using(|_, _| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))).is_err());
        assert_eq!(control.status().phase, "failed");
        assert!(!crate::telemetry::review_gate(control.path()).exists());
        control.start_using(|_, p| test_child(p, "denied")).unwrap();
        wait_for(&control, "failed");
        let status = control.status();
        assert!(!status.running);
        assert!(status.message.contains("权限不足"));
        assert!(!crate::telemetry::review_gate(control.path()).exists());
        control.shutdown().unwrap();
        assert!(control.start_using(|_, _| panic!("spawn while quitting")).is_err());
    }

    #[test]
    fn auto_only_holds_stream_or_diagnostic_and_manual_pause_stays_sticky() {
        let control = make_control();
        control.reconcile_using(false, |_, _| panic!("idle must not launch"));
        assert!(!control.status().running);
        control.diagnostic(true);
        control.reconcile_using(false, |_, p| test_child(p, "full"));
        wait_for(&control, "live");
        let child = control.inner.lock().unwrap().child.as_ref().unwrap().id();
        control.diagnostic(false);
        control.reconcile_using(true, |_, _| panic!("existing bridge must remain owned"));
        assert_eq!(control.inner.lock().unwrap().child.as_ref().unwrap().id(), child);
        control.reconcile_using(false, |_, _| panic!("no longer needed"));
        assert!(!control.status().running);
        assert!(!crate::telemetry::review_gate(control.path()).exists());

        control.stop().unwrap();
        control.diagnostic(true);
        control.reconcile_using(true, |_, _| panic!("explicit pause must not be undone"));
        assert_eq!(control.status().mode, "paused");
        control.restore_automatic();
        control.reconcile_using(false, |_, p| test_child(p, "waiting"));
        assert!(control.status().running);
        control.start_using(|_, _| panic!("promote without spawning duplicate")).unwrap();
        control.diagnostic(false);
        control.reconcile_using(false, |_, _| panic!("manual owns an existing bridge"));
        assert_eq!(control.status().mode, "manual");
        assert!(control.status().running);
        control.shutdown().unwrap();
        control.reconcile_using(true, |_, _| panic!("shutdown cannot restart helper"));
        assert!(!control.status().running);
    }

    #[test]
    fn denied_automatic_attempt_does_not_keep_restarting() {
        let control = make_control();
        control.reconcile_using(true, |_, p| test_child(p, "denied"));
        wait_for(&control, "failed");
        for _ in 0..5 { control.reconcile_using(true, |_, _| panic!("must not loop on permission failure")); }
        control.reconcile_using(false, |_, _| panic!("on no demand"));
        assert_eq!(control.status().phase, "stopped");
        control.reconcile_using(true, |_, p| test_child(p, "waiting"));
        assert!(control.status().running);
        control.shutdown().unwrap();
    }

    #[test]
    fn explicit_stop_closes_stdin_even_before_first_snapshot() {
        let control = make_control();
        control.start_using(|_, p| test_child(p, "waiting")).unwrap();
        assert_eq!(control.status().phase, "waiting");
        control.shutdown().unwrap();
        assert!(!control.status().running);
        assert!(!crate::telemetry::review_gate(control.path()).exists());
    }
}
