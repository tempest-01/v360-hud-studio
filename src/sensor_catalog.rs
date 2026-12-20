//! Versioned read-only companion to a current self-use bridge snapshot.
//! No ambient paths, reads or keys are exposed in Core.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::{self, Read}, path::{Path, PathBuf}};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 2048;
pub use super::expanded_sensor_id as id_from_binding;

pub fn path_for(compact: &Path) -> PathBuf { compact.with_extension("sensors-v1.json") }

pub fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
pub fn fixture_id() -> String { "a".repeat(64) }

#[derive(Debug, Copy, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub enum Kind {
    Voltage, Current, Power, Clock, Temperature, Load, Frequency, Fan, Flow,
    Control, Level, Factor, Data, SmallData, Throughput, TimeSpan, Timing, Energy,
    Noise, Conductivity, Humidity,
    #[serde(other)]
    Other,
}

impl Kind {
    /// LHM 0.9.6 ISensor.cs units. Control is its measured % signal, not a write API.
    pub fn unit(self) -> Option<&'static str> {
        Some(match self {
            Self::Voltage => " V",
            Self::Current => " A",
            Self::Power => " W",
            Self::Clock => " MHz",
            Self::Temperature => "°C",
            Self::Load | Self::Control | Self::Level | Self::Humidity => "%",
            Self::Frequency => " Hz",
            Self::Fan => " RPM",
            Self::Flow => " L/h",
            Self::Factor => "",
            Self::Data => " GiB",
            Self::SmallData => " MiB",
            Self::Throughput => " B/s",
            Self::TimeSpan => " s",
            Self::Timing => " ns",
            Self::Energy => " mWh",
            Self::Noise => " dBA",
            Self::Conductivity => " µS/cm",
            Self::Other => return None,
        })
    }

    pub fn precision(self) -> u8 {
        match self {
            Self::Fan | Self::Frequency | Self::Clock | Self::Throughput => 0,
            Self::Voltage | Self::Current | Self::Factor => 3,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sensor {
    pub id: String,
    pub hardware: String,
    pub name: String,
    pub kind: Kind,
    pub value: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct SensorView<'a> {
    id: &'a str,
    hardware: &'a str,
    name: &'a str,
    kind: Kind,
    value: Option<f64>,
    unit: Option<&'static str>,
    precision: u8,
    bindable: bool,
}

impl Sensor {
    pub fn view(&self) -> SensorView<'_> {
        let unit = self.kind.unit();
        SensorView { id: &self.id, hardware: &self.hardware, name: &self.name, kind: self.kind,
            value: self.value, unit, precision: self.kind.precision(), bindable: unit.is_some() }
    }
}

#[derive(Debug)]
pub struct Catalog {
    pub timestamp_ms: u64,
    pub partial: bool,
    pub sensors: BTreeMap<String, Sensor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    version: u8,
    timestamp_ms: u64,
    partial: bool,
    sensors: Vec<Sensor>,
}

pub enum Status { Missing, Invalid, Fresh(Catalog) }

pub fn read(compact: &Path, stamp: u64) -> Status {
    if compact.file_name().and_then(|n| n.to_str()) != Some("telemetry.json")
        || !super::review_gate(compact).is_file()
    { return Status::Missing; }
    let file = match fs::File::open(path_for(compact)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Status::Missing,
        Err(_) => return Status::Invalid,
    };
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > MAX_BYTES {
        return Status::Invalid;
    }
    let status = decode(&bytes, stamp);
    if !super::review_gate(compact).is_file() { return Status::Missing; }
    status
}

fn decode(bytes: &[u8], stamp: u64) -> Status {
    let Ok(wire) = serde_json::from_slice::<Wire>(bytes) else { return Status::Invalid; };
    if wire.version != 1 || wire.sensors.len() > MAX_ROWS { return Status::Invalid; }
    // Do not mix cycles even if both files would individually be within 3 seconds.
    if wire.timestamp_ms != stamp { return Status::Missing; }
    let mut sensors = BTreeMap::new();
    for mut row in wire.sensors {
        let ok_label = |s: &str| !s.trim().is_empty() && s.len() <= 240 && !s.chars().any(char::is_control);
        if !valid_id(&row.id) || !ok_label(&row.name) || !ok_label(&row.hardware) {
            return Status::Invalid;
        }
        row.value = row.value.filter(|n| n.is_finite() && n.abs() <= 1e18);
        if sensors.insert(row.id.clone(), row).is_some() { return Status::Invalid; }
    }
    Status::Fresh(Catalog { timestamp_ms: stamp, partial: wire.partial, sensors })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_bounds_unicode_and_kind_are_validated() {
        let id = fixture_id();
        let row = json!({"id":id, "hardware":"主板 🧪", "name":"未知转速", "kind":"Fan","value":0});
        let mut doc = json!({"version":1,"timestamp_ms":42,"partial":false,"sensors":[row]});
        let decode_doc = |doc: &serde_json::Value, stamp| decode(&serde_json::to_vec(doc).unwrap(), stamp);
        let Status::Fresh(c) = decode_doc(&doc, 42) else { panic!("valid snapshot failed") };
        assert_eq!(c.sensors[&id].value, Some(0.0));
        assert_eq!(c.sensors[&id].kind.unit(), Some(" RPM"));
        assert!(matches!(decode_doc(&doc, 43), Status::Missing));
        doc["sensors"][0]["kind"] = json!("FutureSensor");
        doc["sensors"][0]["value"] = json!(1e30);
        let Status::Fresh(c) = decode_doc(&doc, 42) else { panic!("forward kind failed") };
        assert_eq!(c.sensors[&id].value, None);
        assert!(!c.sensors[&id].view().bindable);
        doc["version"] = json!(99);
        assert!(matches!(decode_doc(&doc, 42), Status::Invalid));
        doc["version"] = json!(1);
        let repeated = doc["sensors"][0].clone();
        doc["sensors"] = json!([repeated, repeated]);
        assert!(matches!(decode_doc(&doc, 42), Status::Invalid));
        doc["sensors"] = json!(vec![repeated; MAX_ROWS + 1]);
        assert!(matches!(decode_doc(&doc, 42), Status::Invalid));
        assert!(id_from_binding(&format!("lhm.{id}")).is_some());
        assert!(id_from_binding("lhm.any-path").is_none());
    }
}
