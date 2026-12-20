//! Telemetry snapshot read from the sensor bridge.
//!
//! The bridge writes a JSON document once per second. This module reads it,
//! keeps the last good values around and reports how fresh they are.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

#[cfg(feature = "sensor-review")]
#[path = "sensor_catalog.rs"]
pub mod catalog;

/// Core has no configured sensor provider and never ingests ambient telemetry.
pub const CORE_NO_BRIDGE: bool = cfg!(feature = "core-no-bridge");

/// All profiles can recognize the *syntax* so a shared layout shows its fallback.
/// Only the sensor-review profile contains a catalogue reader or sensor values.
pub fn expanded_sensor_id(key: &str) -> Option<&str> {
    let id = key.strip_prefix("lhm.")?;
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then_some(id)
}


#[cfg(all(feature = "core-no-bridge", feature = "sensor-review"))]
compile_error!("Core and sensor-review are mutually exclusive package profiles");

#[cfg(feature = "sensor-review")]
pub enum ReviewReading { Missing, Invalid, Stale, Fresh(Box<Snapshot>) }

#[cfg(feature = "sensor-review")]
pub fn review_gate(path: &Path) -> PathBuf { path.with_extension("active") }

#[cfg(feature = "sensor-review")]
pub fn read_review_snapshot(path: &Path) -> ReviewReading {
    use std::io::Read;
    if path.file_name().and_then(|n| n.to_str()) != Some("telemetry.json")
        || fs::metadata(review_gate(path)).ok().is_none_or(|m| !m.is_file()) {
        return ReviewReading::Missing;
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ReviewReading::Missing,
        Err(_) => return ReviewReading::Invalid,
    };
    let mut bytes = Vec::new();
    if file.take(16_385).read_to_end(&mut bytes).is_err() || bytes.len() > 16_384 {
        return ReviewReading::Invalid;
    }
    let Ok(serde_json::Value::Object(json)) = serde_json::from_slice(&bytes) else { return ReviewReading::Invalid; };
    let names = ["timestamp_ms","cpu_temp","cpu_load","cpu_name","gpu_temp","gpu_load","gpu_fan_rpm",
        "gpu_name","cpu_fan_rpm","sys_fan_rpm","pump_rpm","mb_temp","cpu_power","gpu_power",
        "gpu_mem_used_mb","gpu_mem_total_mb","mem_used_mb","mem_total_mb","mem_percent"];
    if json.len() != names.len() || names.iter().any(|key| !json.contains_key(*key))
        || !json.get("cpu_name").is_some_and(|v| v.is_string())
        || !json.get("gpu_name").is_some_and(|v| v.is_string()) {
        return ReviewReading::Invalid;
    }
    let Ok(values) = serde_json::from_value::<Snapshot>(serde_json::Value::Object(json)) else { return ReviewReading::Invalid; };
    let Some(stamp) = values.timestamp_ms.and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
        else { return ReviewReading::Invalid; };
    match stamp.elapsed() {
        Ok(age) if age <= STALE_AFTER && review_gate(path).is_file() => ReviewReading::Fresh(Box::new(values)),
        Ok(_) => ReviewReading::Stale,
        Err(_) => ReviewReading::Invalid,
    }
}

#[cfg(feature = "sensor-review")]
pub fn review_fields(s: &Snapshot) -> Vec<&'static str> {
    [
        ("cpu_temp", s.cpu_temp),
        ("cpu_load", s.cpu_load),
        ("cpu_power", s.cpu_power),
        ("gpu_temp", s.gpu_temp),
        ("gpu_load", s.gpu_load),
        ("gpu_power", s.gpu_power),
        ("gpu_fan_rpm", s.gpu_fan_rpm),
        ("cpu_fan_rpm", s.cpu_fan_rpm),
        ("sys_fan_rpm", s.sys_fan_rpm),
        ("pump_rpm", s.pump_rpm),
        ("mb_temp", s.mb_temp),
        ("gpu_mem_used_mb", s.gpu_mem_used_mb),
        ("gpu_mem_total_mb", s.gpu_mem_total_mb),
        ("mem_percent", s.mem_percent),
        ("mem_used_mb", s.mem_used_mb),
        ("mem_total_mb", s.mem_total_mb),
    ].into_iter().filter(|(_, value)| value.is_some_and(f64::is_finite)).map(|(key, _)| key).collect()
}

/// A single reading as written by the bridge. Missing sensors are `None`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Snapshot {
    #[cfg(feature = "sensor-review")]
    #[serde(skip)]
    pub catalog: Option<std::sync::Arc<catalog::Catalog>>,
    /// Unix milliseconds when the bridge produced this snapshot.
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
    #[serde(default)]
    pub cpu_temp: Option<f64>,
    #[serde(default)]
    pub cpu_load: Option<f64>,
    #[serde(default)]
    pub cpu_power: Option<f64>,
    #[serde(default)]
    pub gpu_temp: Option<f64>,
    #[serde(default)]
    pub gpu_load: Option<f64>,
    #[serde(default)]
    pub gpu_power: Option<f64>,
    #[serde(default)]
    pub gpu_fan_rpm: Option<f64>,
    #[serde(default)]
    pub gpu_mem_used_mb: Option<f64>,
    #[serde(default)]
    pub gpu_mem_total_mb: Option<f64>,
    #[serde(default)]
    pub mem_percent: Option<f64>,
    #[serde(default)]
    pub mem_used_mb: Option<f64>,
    #[serde(default)]
    pub mem_total_mb: Option<f64>,
    #[serde(default)]
    pub cpu_fan_rpm: Option<f64>,
    #[serde(default)]
    pub sys_fan_rpm: Option<f64>,
    #[serde(default)]
    pub pump_rpm: Option<f64>,
    #[serde(default)]
    pub mb_temp: Option<f64>,
}

/// Data beyond this age is considered stale.
pub const STALE_AFTER: Duration = Duration::from_secs(3);

/// A snapshot plus the freshness verdict.
#[derive(Debug, Clone)]
pub struct Reading {
    pub values: Snapshot,
    /// True while the file was updated recently.
    pub online: bool,
    /// Seconds since the bridge last wrote, when known.
    pub age: Option<Duration>,
}

/// Reads the bridge output file and tracks freshness.
pub struct TelemetrySource {
    path: PathBuf,
    last: Option<Snapshot>,
    last_seen: Option<SystemTime>,
    enabled: bool,
    #[cfg(feature = "sensor-review")] strict: bool,
    #[cfg(feature = "sensor-review")] last_catalog: Option<std::sync::Arc<catalog::Catalog>>,
}

impl TelemetrySource {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            last: None,
            last_seen: None,
            enabled: true,
            #[cfg(feature = "sensor-review")] strict: false,
            #[cfg(feature = "sensor-review")] last_catalog: None,
        }
    }

    pub fn for_application(path: impl AsRef<Path>) -> Self {
        let mut source = Self::new(path);
        source.enabled = !CORE_NO_BRIDGE;
        #[cfg(feature = "sensor-review")]
        { source.strict = true; }
        source
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read the file. When it cannot be parsed the previous values are kept
    /// and the reading is marked stale.
    pub fn poll(&mut self) -> Reading {
        if !self.enabled {
            return Reading { values: Snapshot::default(), online: false, age: None };
        }
        #[cfg(feature = "sensor-review")]
        if self.strict {
            return match read_review_snapshot(&self.path) {
                ReviewReading::Fresh(mut values) => {
                    if let Some(stamp) = values.timestamp_ms {
                        if !self.last_catalog.as_ref().is_some_and(|catalog| catalog.timestamp_ms == stamp) {
                            self.last_catalog = match catalog::read(&self.path, stamp) {
                                catalog::Status::Fresh(v) => Some(std::sync::Arc::new(v)),
                                _ => None,
                            };
                        }
                        values.catalog = self.last_catalog.clone();
                    }
                    Reading { values: *values, online: true, age: None }
                }
                _ => {
                    self.last_catalog = None;
                    Reading { values: Snapshot::default(), online: false, age: None }
                },
            };
        }
        let mut online = false;
        let mut age = None;

        if let Ok(text) = fs::read_to_string(&self.path) {
            if let Ok(snapshot) = serde_json::from_str::<Snapshot>(&text) {
                let stamp = snapshot
                    .timestamp_ms
                    .map(|ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms))
                    .unwrap_or_else(SystemTime::now);
                self.last_seen = Some(stamp);
                self.last = Some(snapshot);
            }
        }

        if let Some(stamp) = self.last_seen {
            match stamp.elapsed() {
                Ok(elapsed) => {
                    age = Some(elapsed);
                    online = elapsed <= STALE_AFTER;
                }
                // A stamp in the future cannot be trusted as fresh data.
                Err(_) => {
                    age = None;
                    online = false;
                }
            }
        }

        let values = self.last.clone().unwrap_or_default();
        Reading {
            values,
            online,
            age,
        }
    }

    /// True when the bridge file has never been written.
    pub fn never_seen(&self) -> bool {
        self.last.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("telemetry.json");
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn application_uses_telemetry_only_in_bridge_capable_builds() {
        let dir = std::env::temp_dir().join(format!("vh-telemetry-profile-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let fixture = write(&dir, r#"{"cpu_temp":51.5}"#);
        let mut source = TelemetrySource::for_application(&fixture);
        let reading = source.poll();
        if CORE_NO_BRIDGE || cfg!(feature = "sensor-review") {
            assert!(!reading.online);
            assert_eq!(reading.values.cpu_temp, None);
            assert!(source.never_seen());
        } else {
            assert!(reading.online);
            assert_eq!(reading.values.cpu_temp, Some(51.5));
        }
        let _ = fs::remove_file(fixture);
        let _ = fs::remove_dir(dir);
    }

    #[test]
    fn missing_file_yields_offline_reading() {
        let mut source = TelemetrySource::new(Path::new("does-not-exist.json"));
        let reading = source.poll();
        assert!(!reading.online);
        assert!(source.never_seen());
    }

    #[test]
    fn fresh_snapshot_is_online() {
        let dir = std::env::temp_dir().join(format!("vh-telemetry-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = write(&dir, r#"{"cpu_temp":51.5,"cpu_load":12.5}"#);
        let mut source = TelemetrySource::new(&path);
        let reading = source.poll();
        assert!(reading.online);
        assert_eq!(reading.values.cpu_temp, Some(51.5));
        assert_eq!(reading.values.cpu_load, Some(12.5));
        assert_eq!(reading.values.gpu_temp, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_timestamp_is_stale_but_values_are_kept() {
        let dir = std::env::temp_dir().join(format!("vh-telemetry-old-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let old_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            - 10_000;
        let path = write(
            &dir,
            &format!(r#"{{"timestamp_ms":{old_ms},"cpu_temp":51.5}}"#),
        );
        let mut source = TelemetrySource::new(&path);
        let reading = source.poll();
        assert!(!reading.online, "snapshot older than 3 s must be stale");
        assert_eq!(reading.values.cpu_temp, Some(51.5), "stale values are kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_cpu_temp_is_not_treated_as_missing() {
        let dir = std::env::temp_dir().join(format!("vh-telemetry-zero-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = write(&dir, r#"{"cpu_temp":0}"#);
        let mut source = TelemetrySource::new(&path);
        let reading = source.poll();
        assert_eq!(reading.values.cpu_temp, Some(0.0));
        let _ = fs::remove_dir_all(&dir);
    }
}
