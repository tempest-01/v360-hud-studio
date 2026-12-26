//! Versioned HUD layout model, independent of rendering and telemetry.
//!
//! V1 documents contain `version: 1`, a `nodes` array, optional `background`
//! and `mask`, and optional `fragments` (an object mapping names to node arrays).
//! Every node has `id` and `type`, with optional parent-relative `x` and `y`.
//! IDs are unique in the scene or within a fragment definition; use the
//! reference ancestors plus the node ID to identify a rendered instance.
//! JSONC permits line comments, block comments and trailing commas.
//!
//! File, syntax and document-envelope errors return `Err`. Invalid elements
//! return diagnostics and are omitted, while valid siblings remain usable.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 1;
pub const MAX_CONFIG_BYTES: usize = 512 * 1024;
pub const MAX_NODES: usize = 2048;
pub const MAX_FRAGMENTS: usize = 256;
pub const MAX_DEPTH: usize = 32;
pub const MAX_EXPANDED_NODES: usize = 4096;
pub const MAX_POLYGON_POINTS: usize = 256;

const MAX_COORD: f32 = 16_384.0;
const MAX_TEXT_BYTES: usize = 2048;
const MAX_ID_BYTES: usize = 64;
const MAX_PATH_BYTES: usize = 1024;
const MAX_LABELS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub [u8; 4]);

const BLACK: Color = Color([0, 0, 0, 255]);
const WHITE: Color = Color([255, 255, 255, 255]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAnchor {
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Cover,
    Contain,
    Center,
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircleMask {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub color: Color,
}

/// Square background crop. Offsets describe the camera position across the
/// available source overflow, not canvas coordinates; the frame stays filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackgroundView {
    pub zoom: u16,
    pub pan_x: i16,
    pub pan_y: i16,
}
impl Default for BackgroundView {
    fn default() -> Self { Self { zoom: 100, pan_x: 0, pan_y: 0 } }
}
impl BackgroundView {
    pub fn valid(self) -> bool {
        (100..=300).contains(&self.zoom)
            && (-1000..=1000).contains(&self.pan_x)
            && (-1000..=1000).contains(&self.pan_y)
    }

    pub fn window(self, w: u32, h: u32, sar: f64) -> [f64; 4] {
        let (w, h) = (f64::from(w), f64::from(h));
        let zoom = 100.0 / f64::from(self.zoom);
        let cw = (w.min(h / sar) * zoom).max(1.0);
        let ch = (h.min(w * sar) * zoom).max(1.0);
        let position = |remaining: f64, pan: i16| remaining * (f64::from(pan) + 1000.0) / 2000.0;
        [position(w - cw, self.pan_x), position(h - ch, self.pan_y), cw, ch]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub version: u32,
    pub background: Color,
    pub background_media: Option<Node>,
    pub background_view: BackgroundView,
    pub mask: Option<CircleMask>,
    /// Scene in paint order. Fragment reference nodes have expanded children.
    pub nodes: Vec<Node>,
    /// Validated definitions in source form. References here have no children.
    pub fragments: BTreeMap<String, Vec<Node>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gauge {
    pub style: String,
    pub start: f32,
    pub end: f32,
    pub ticks: usize,
    pub thickness: f32,
    pub warning: f32,
    pub alert: Color,
    pub palette: String,
    pub caution: Option<f32>,
    pub mid: Color,
    pub pointer: Option<Color>,
    pub labels: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub hidden: bool,
    pub locked: bool,
    pub id: String,
    /// JSON path of the node definition, including when instantiated by a reference.
    pub source_path: String,
    pub x: f32,
    pub y: f32,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Text {
        /// Literal text, a `{data.key}` template, or a prefix when `data` is set.
        text: String,
        data: Option<String>,
        unit: Option<String>,
        fallback: Option<String>,
        size: f32,
        width: Option<f32>,
        color: Color,
        font: Option<String>,
        align: Align,
        anchor: TextAnchor,
        precision: u8,
        labels: BTreeMap<String, String>,
    },
    Rect {
        width: f32,
        height: f32,
        color: Color,
    },
    Polygon {
        points: Vec<[f32; 2]>,
        color: Color,
    },
    Image {
        path: PathBuf,
        width: f32,
        height: f32,
        fit: Fit,
    },
    Video {
        path: PathBuf,
        width: f32,
        height: f32,
        fit: Fit,
    },
    Progress {
        gauge: Option<Gauge>,
        width: f32,
        height: f32,
        value: Option<f32>,
        data: Option<String>,
        min: f32,
        max: f32,
        color: Color,
        background: Option<Color>,
        fallback: Option<f32>,
        radius: f32,
        direction: Direction,
    },
    Line {
        x2: f32,
        y2: f32,
        width: f32,
        color: Color,
    },
    Arrow {
        direction: Direction,
        width: f32,
        height: f32,
        color: Color,
    },
    Icon {
        name: String,
        size: f32,
        color: Color,
    },
    Group {
        children: Vec<Node>,
    },
    Fragment {
        reference: String,
        children: Vec<Node>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub source: Option<PathBuf>,
    pub path: String,
    pub message: String,
    /// One-based coordinates when a syntax location is available.
    pub line: Option<usize>,
    pub column: Option<usize>,
}

impl Diagnostic {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            source: None,
            path: path.into(),
            message: message.into(),
            line: None,
            column: None,
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(source) = &self.source {
            write!(f, "{}:", source.display())?;
        }
        if let (Some(line), Some(column)) = (self.line, self.column) {
            write!(f, "{line}:{column}: ")?;
        }
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for Diagnostic {}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigReport {
    pub config: Config,
    pub diagnostics: Vec<Diagnostic>,
}

/// Reads at most `MAX_CONFIG_BYTES + 1` bytes from a UTF-8 config file.
/// Asset paths remain relative to the configuration's directory.
pub fn load_config(path: &Path) -> Result<ConfigReport, Diagnostic> {
    let with_source = |mut error: Diagnostic| {
        error.source = Some(path.to_owned());
        error
    };
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|file| {
        file.take((MAX_CONFIG_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
    });
    read.map_err(|err| with_source(Diagnostic::new("$", format!("cannot read config: {err}"))))?;
    check_size(bytes.len()).map_err(with_source)?;
    let source = std::str::from_utf8(&bytes).map_err(|err| {
        with_source(syntax_error(
            "config must be UTF-8",
            &bytes,
            err.valid_up_to(),
        ))
    })?;
    let mut report = parse_jsonc(source).map_err(with_source)?;
    for error in &mut report.diagnostics {
        error.source = Some(path.to_owned());
    }
    Ok(report)
}

pub fn parse_jsonc(source: &str) -> Result<ConfigReport, Diagnostic> {
    check_size(source.len())?;
    let json = normalize_jsonc(source)?;
    let document: Value = serde_json::from_slice(&json).map_err(|error| {
        let mut result = Diagnostic::new("$", format!("invalid JSONC: {error}"));
        result.line = Some(error.line().max(1));
        result.column = Some(error.column().max(1));
        result
    })?;
    let root = Fields::new(&document, "$")?;
    match root.required("version")?.as_u64() {
        Some(version) if version == u64::from(VERSION) => {}
        Some(version) => {
            return Err(root.error(
                "version",
                format!("unsupported version {version}; expected {VERSION}"),
            ));
        }
        None => return Err(root.error("version", "expected an integer schema version")),
    }
    root.allow(&["version", "nodes", "fragments", "background", "backgroundMedia", "mask"])?;
    let background = root.optional("background", parse_color)?.unwrap_or(BLACK);
    let mask = parse_mask(root.object.get("mask"))?;
    let (background_media, background_view) = parse_background_media(root.object.get("backgroundMedia"))?;
    let mut validator = Validator::default();
    let mut nodes = validator.nodes(root.array("nodes")?, "$.nodes", 1, &mut BTreeSet::new());
    let mut fragments = BTreeMap::new();
    if let Some(value) = root.object.get("fragments") {
        let definitions = Fields::new(value, "$.fragments")?;
        for (index, (name, value)) in definitions.object.iter().enumerate() {
            if index == MAX_FRAGMENTS {
                validator.diagnostics.push(Diagnostic::new(
                    "$.fragments",
                    format!("at most {MAX_FRAGMENTS} fragment definitions are allowed"),
                ));
                break;
            }
            let path = member("$.fragments", name);
            if !identifier(name) {
                validator
                    .diagnostics
                    .push(Diagnostic::new(path, "invalid fragment ID"));
                continue;
            }
            match as_array(value, &path) {
                Ok(array) => {
                    fragments.insert(
                        name.clone(),
                        validator.nodes(array, &path, 1, &mut BTreeSet::new()),
                    );
                }
                Err(error) => validator.diagnostics.push(error),
            }
        }
    }
    validator.validate_references(&mut nodes, &mut fragments);
    let nodes = validator.expand(&nodes, &fragments, 1, &mut 0);
    Ok(ConfigReport {
        config: Config {
            version: VERSION,
            background,
            background_media,
            background_view,
            mask,
            nodes,
            fragments,
        },
        diagnostics: validator.diagnostics,
    })
}

fn parse_background_media(value: Option<&Value>) -> Result<(Option<Node>, BackgroundView), Diagnostic> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok((None, BackgroundView::default())); };
    let fields = Fields::new(value, "$.backgroundMedia")?;
    fields.allow(&["type", "path", "view"])?;
    let view = match fields.object.get("view") {
        None => BackgroundView::default(),
        Some(value) => serde_json::from_value::<BackgroundView>(value.clone()).ok()
            .filter(|view| view.valid()).ok_or_else(|| fields.error("view", "expected integer zoom (100..300), panX and panY (-1000..1000)"))?,
    };
    let path = parse_path(fields.required("path")?).map_err(|msg| fields.error("path", msg))?;
    let text = path.to_str().ok_or_else(|| fields.error("path", "expected a UTF-8 path"))?;
    if text.split(['/', '\\']).any(|part| matches!(part, "." | "..")) {
        return Err(fields.error("path", "background must be a local file relative to this layout (without dot segments)"));
    }
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("");
    let kind = match fields.required("type")?.as_str() {
        Some("image") if extension.eq_ignore_ascii_case("png") => NodeKind::Image { path, width: 480.0, height: 480.0, fit: Fit::Cover },
        Some("video") if extension.eq_ignore_ascii_case("mp4") => NodeKind::Video { path, width: 480.0, height: 480.0, fit: Fit::Cover },
        Some("image" | "video") => return Err(fields.error("path", "background requires a .png image or .mp4 video matching its type")),
        _ => return Err(fields.error("type", "expected image or video")),
    };
    Ok((Some(Node { hidden:false, locked:false, id: "background-media".into(), source_path: "$.backgroundMedia".into(), x: 0.0, y: 0.0, kind }), view))
}

fn check_size(len: usize) -> Result<(), Diagnostic> {
    if len > MAX_CONFIG_BYTES {
        return Err(Diagnostic::new(
            "$",
            format!("configuration exceeds {MAX_CONFIG_BYTES} bytes"),
        ));
    }
    Ok(())
}

fn syntax_error(message: &str, source: &[u8], offset: usize) -> Diagnostic {
    let mut error = Diagnostic::new("$", message);
    let prefix = &source[..offset];
    error.line = Some(1 + prefix.iter().filter(|&&byte| byte == b'\n').count());
    error.column = Some(
        prefix
            .iter()
            .rev()
            .take_while(|&&byte| byte != b'\n')
            .count()
            + 1,
    );
    error
}

/// Replace comments and trailing commas with whitespace, keeping byte offsets.
fn normalize_jsonc(source: &str) -> Result<Vec<u8>, Diagnostic> {
    let input = source.as_bytes();
    let mut output = input.to_vec();
    let mut index = 0;
    if input.starts_with(b"\xef\xbb\xbf") {
        output[..3].fill(b' ');
        index = 3;
    }
    let mut inside_string = false;
    let mut previous = None;
    let mut trailing_candidate = None;
    while index < input.len() {
        let byte = input[index];
        if inside_string {
            match byte {
                b'\\' if index + 1 < input.len() => index += 1,
                b'"' => {
                    inside_string = false;
                    previous = Some(byte);
                }
                _ => {}
            }
            index += 1;
            continue;
        }
        if input[index..].starts_with(b"//") {
            while index < input.len() && !matches!(input[index], b'\r' | b'\n') {
                output[index] = b' ';
                index += 1;
            }
            continue;
        }
        if input[index..].starts_with(b"/*") {
            let start = index;
            index += 2;
            while index + 1 < input.len() && !input[index..].starts_with(b"*/") {
                index += 1;
            }
            if index + 1 >= input.len() {
                return Err(syntax_error("unterminated block comment", input, start));
            }
            index += 2;
            for byte in &mut output[start..index] {
                if !matches!(*byte, b'\r' | b'\n') {
                    *byte = b' ';
                }
            }
            continue;
        }
        if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            if let Some(comma) = trailing_candidate.take()
                && matches!(byte, b'}' | b']')
            {
                output[comma] = b' ';
            }
            if byte == b',' && !matches!(previous, None | Some(b'[' | b'{' | b',' | b':')) {
                trailing_candidate = Some(index);
            }
            inside_string = byte == b'"';
            previous = Some(byte);
        }
        index += 1;
    }
    Ok(output)
}

fn member(path: &str, key: &str) -> String {
    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        format!("{path}.{key}")
    } else {
        format!("{path}[{}]", Value::String(key.to_owned()))
    }
}

fn indexed(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

struct Fields<'a> {
    object: &'a Map<String, Value>,
    path: &'a str,
}

impl<'a> Fields<'a> {
    fn new(value: &'a Value, path: &'a str) -> Result<Self, Diagnostic> {
        let object = value
            .as_object()
            .ok_or_else(|| Diagnostic::new(path, "expected an object"))?;
        Ok(Self { object, path })
    }

    fn error(&self, key: &str, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(member(self.path, key), message)
    }

    fn required(&self, key: &str) -> Result<&'a Value, Diagnostic> {
        self.object
            .get(key)
            .ok_or_else(|| self.error(key, "required field is missing"))
    }

    fn get<T>(
        &self,
        key: &str,
        parse: impl FnOnce(&Value) -> Result<T, &'static str>,
    ) -> Result<T, Diagnostic> {
        parse(self.required(key)?).map_err(|message| self.error(key, message))
    }

    fn optional<T>(
        &self,
        key: &str,
        parse: impl FnOnce(&Value) -> Result<T, &'static str>,
    ) -> Result<Option<T>, Diagnostic> {
        self.object
            .get(key)
            .map(|value| parse(value).map_err(|message| self.error(key, message)))
            .transpose()
    }

    fn array(&self, key: &str) -> Result<&'a [Value], Diagnostic> {
        as_array(self.required(key)?, &member(self.path, key))
    }

    fn allow(&self, allowed: &[&str]) -> Result<(), Diagnostic> {
        self.allow_with(allowed, &[])
    }

    fn allow_with(&self, allowed: &[&str], common: &[&str]) -> Result<(), Diagnostic> {
        if let Some(key) = self
            .object
            .keys()
            .find(|key| !allowed.contains(&key.as_str()) && !common.contains(&key.as_str()))
        {
            return Err(self.error(key, "unknown field"));
        }
        Ok(())
    }
}

fn as_array<'a>(value: &'a Value, path: &str) -> Result<&'a [Value], Diagnostic> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| Diagnostic::new(path, "expected an array"))
}

fn parse_text(value: &Value) -> Result<String, &'static str> {
    let text = value.as_str().ok_or("expected a string")?;
    if text.len() > MAX_TEXT_BYTES {
        return Err("string is too long");
    }
    Ok(text.to_owned())
}

fn parse_id(value: &Value) -> Result<String, &'static str> {
    let id = value.as_str().ok_or("expected an ID string")?;
    if !identifier(id) {
        return Err("expected 1 to 64 ASCII letters, digits, underscores or hyphens");
    }
    Ok(id.to_owned())
}

fn parse_data(value: &Value) -> Result<String, &'static str> {
    let key = value.as_str().ok_or("expected a data key string")?;
    if key.len() > 128 || !key.split('.').all(identifier) {
        return Err("expected a data key with nonempty dot-separated identifiers");
    }
    Ok(key.to_owned())
}

fn parse_number(value: &Value) -> Result<f32, &'static str> {
    let number = value.as_f64().ok_or("expected a number")? as f32;
    if !number.is_finite() {
        return Err("number is outside the finite f32 range");
    }
    Ok(number)
}

fn parse_coordinate(value: &Value) -> Result<f32, &'static str> {
    let coordinate = parse_number(value)?;
    if coordinate.abs() > MAX_COORD {
        return Err("coordinate must be between -16384 and 16384");
    }
    Ok(coordinate)
}

fn parse_dimension(value: &Value) -> Result<f32, &'static str> {
    let size = parse_coordinate(value)?;
    if size <= 0.0 {
        return Err("dimension must be positive");
    }
    Ok(size)
}

fn parse_radius(value: &Value) -> Result<f32, &'static str> {
    let radius = parse_coordinate(value)?;
    if radius < 0.0 {
        return Err("radius must be nonnegative");
    }
    Ok(radius)
}

fn parse_color(value: &Value) -> Result<Color, &'static str> {
    let value = value
        .as_str()
        .and_then(|s| s.strip_prefix('#'))
        .ok_or("expected #RRGGBB or #RRGGBBAA")?;
    if !matches!(value.len(), 6 | 8) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected #RRGGBB or #RRGGBBAA");
    }
    let mut rgba = [255; 4];
    for i in (0..value.len()).step_by(2) {
        rgba[i / 2] = u8::from_str_radix(&value[i..i + 2], 16).expect("validated hex digits");
    }
    Ok(Color(rgba))
}

fn parse_path(value: &Value) -> Result<PathBuf, &'static str> {
    let path = value.as_str().ok_or("expected an asset path string")?;
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with(['/', '\\'])
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        || path.ends_with(['/', '\\'])
    {
        return Err("expected a relative asset file path (up to 1024 bytes)");
    }
    let mut components = path.split(['/', '\\']);
    if matches!(components.next_back(), Some("." | ".."))
        || path.split(['/', '\\']).any(|part| {
            if matches!(part, "." | "..") {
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
            part.is_empty() || part.ends_with([' ', '.']) || device
        })
    {
        return Err("invalid Windows asset path component");
    }
    Ok(PathBuf::from(path))
}

fn parse_font(value: &Value) -> Result<String, &'static str> {
    let name = value.as_str().ok_or("expected a font name string")?;
    if name.contains(['/', '\\']) || name.len() > MAX_ID_BYTES {
        return Err("expected a built-in font name or a single filename up to 64 bytes");
    }
    parse_path(value)?;
    Ok(name.to_owned())
}

fn parse_direction(value: &Value) -> Result<Direction, &'static str> {
    match value.as_str() {
        Some("up") => Ok(Direction::Up),
        Some("down") => Ok(Direction::Down),
        Some("left") => Ok(Direction::Left),
        Some("right") => Ok(Direction::Right),
        _ => Err("expected up, down, left or right"),
    }
}

fn parse_align(value: &Value) -> Result<Align, &'static str> {
    match value.as_str() {
        Some("left") => Ok(Align::Left),
        Some("center") => Ok(Align::Center),
        Some("right") => Ok(Align::Right),
        _ => Err("expected left, center or right"),
    }
}

fn parse_text_anchor(value: &Value) -> Result<TextAnchor, &'static str> {
    match value.as_str() {
        Some("top") => Ok(TextAnchor::Top),
        Some("bottom") => Ok(TextAnchor::Bottom),
        _ => Err("expected top or bottom"),
    }
}

pub fn editor_settings_path(root: &Path) -> PathBuf {
    root.join("config").join("editor-settings.json")
}

fn ffmpeg_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir.is_absolute() { out.push(dir.join("ffmpeg.exe")); }
        }
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        out.push(PathBuf::from(program_files).join("ffmpeg/bin/ffmpeg.exe"));
    }
    out.push(PathBuf::from(r"C:\\ffmpeg\\bin\\ffmpeg.exe"));
    out
}

pub fn ffmpeg_local_absolute(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || !path.is_file() { return None; }
    let canonical = path.canonicalize().ok()?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(canonical.components().next(), Some(Component::Prefix(p)) if
            matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) {
            return None;
        }
    }
    Some(canonical)
}

// Auto-detection never runs an executable from the current working directory
// or its descendants, even via an absolute PATH entry or directory junction.
fn ffmpeg_auto_candidate(path: &Path, cwd: &Path) -> Option<PathBuf> {
    let canonical = ffmpeg_local_absolute(path)?;
    if canonical.ancestors().any(|entry| {
        #[cfg(windows)] { entry.to_string_lossy().eq_ignore_ascii_case(&cwd.to_string_lossy()) }
        #[cfg(not(windows))] { entry == cwd }
    }) {
        return None;
    }
    Some(canonical)
}

pub fn ffmpeg_path() -> Result<PathBuf, String> {
    ffmpeg_path_in(&crate::project_root::resource_root())
}

pub fn ffmpeg_path_in(root: &Path) -> Result<PathBuf, String> {
    resolve_ffmpeg(root, std::env::var_os("VALKYRIE_FFMPEG"), ffmpeg_candidates)
}

// Read the persisted selection in both the editor and the separately launched
// CLI. Never cache it in the editor process: a running CLI can pick up changes.
fn resolve_ffmpeg(
    root: &Path,
    env: Option<std::ffi::OsString>,
    candidates: impl FnOnce() -> Vec<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(value) = env {
        return ffmpeg_local_absolute(Path::new(&value))
            .ok_or_else(|| "VALKYRIE_FFMPEG 指定的本地绝对路径无效".into());
    }
    if let Ok(data) = std::fs::read(editor_settings_path(root)) {
        if let Ok(settings) = serde_json::from_slice::<Value>(&data) {
            if let Some(path) = settings.get("ffmpeg").and_then(Value::as_str) {
                return ffmpeg_local_absolute(Path::new(path))
                    .ok_or_else(|| "之前选择的 FFmpeg 已不存在，请重新选择".into());
            }
        }
    }
    if let Some(cwd) = std::env::current_dir().ok().and_then(|p| p.canonicalize().ok()) {
        if let Some(path) = candidates().iter().find_map(|path| ffmpeg_auto_candidate(path, &cwd)) {
            return Ok(path);
        }
    }
    Err("未找到外置 FFmpeg".into())
}

fn parse_fit(value: &Value) -> Result<Fit, &'static str> {
    match value.as_str() {
        Some("cover") => Ok(Fit::Cover),
        Some("contain") => Ok(Fit::Contain),
        Some("center") => Ok(Fit::Center),
        Some("fill") => Ok(Fit::Fill),
        _ => Err("expected cover, contain, center or fill"),
    }
}

fn parse_precision(value: &Value) -> Result<u8, &'static str> {
    match value.as_u64() {
        Some(value @ 0..=6) => Ok(value as u8),
        _ => Err("expected an integer from 0 to 6"),
    }
}

fn parse_mask(value: Option<&Value>) -> Result<Option<CircleMask>, Diagnostic> {
    let Some(value) = value else { return Ok(None) };
    let defaults = CircleMask {
        x: 240.0,
        y: 240.0,
        radius: 220.0,
        color: BLACK,
    };
    match value.as_str() {
        Some("none") => Ok(None),
        Some("circle") => Ok(Some(defaults)),
        _ if value.is_object() => {
            let fields = Fields::new(value, "$.mask")?;
            fields.allow(&["x", "y", "radius", "color"])?;
            Ok(Some(CircleMask {
                x: fields
                    .optional("x", parse_coordinate)?
                    .unwrap_or(defaults.x),
                y: fields
                    .optional("y", parse_coordinate)?
                    .unwrap_or(defaults.y),
                radius: fields
                    .optional("radius", parse_dimension)?
                    .unwrap_or(defaults.radius),
                color: fields
                    .optional("color", parse_color)?
                    .unwrap_or(defaults.color),
            }))
        }
        _ => Err(Diagnostic::new(
            "$.mask",
            "expected none, circle or a circle mask object",
        )),
    }
}

const COMMON_FIELDS: &[&str] = &["hidden","locked","id", "type", "x", "y"];

#[derive(Default)]
struct Validator {
    source_nodes: usize,
    source_limited: bool,
    expansion_limited: bool,
    diagnostics: Vec<Diagnostic>,
}

impl Validator {
    fn nodes(
        &mut self,
        array: &[Value],
        path: &str,
        depth: usize,
        ids: &mut BTreeSet<String>,
    ) -> Vec<Node> {
        if depth > MAX_DEPTH && !array.is_empty() {
            self.diagnostics.push(Diagnostic::new(
                path,
                format!("node depth exceeds {MAX_DEPTH}"),
            ));
            return Vec::new();
        }
        let mut output = Vec::new();
        for (index, value) in array.iter().enumerate() {
            let path = indexed(path, index);
            if self.source_nodes == MAX_NODES {
                if !self.source_limited {
                    self.source_limited = true;
                    self.diagnostics.push(Diagnostic::new(
                        path,
                        format!("source node count exceeds {MAX_NODES}"),
                    ));
                }
                break;
            }
            self.source_nodes += 1;
            match self.node(value, &path, depth, ids) {
                Ok(node) => output.push(node),
                Err(error) => self.diagnostics.push(error),
            }
        }
        output
    }

    fn node(
        &mut self,
        value: &Value,
        path: &str,
        depth: usize,
        ids: &mut BTreeSet<String>,
    ) -> Result<Node, Diagnostic> {
        let fields = Fields::new(value, path)?;
        let id = fields.get("id", parse_id)?;
        if ids.contains(&id) {
            return Err(fields.error("id", format!("duplicate node ID `{id}`")));
        }
        let x = fields.optional("x", parse_coordinate)?.unwrap_or(0.0);
        let y = fields.optional("y", parse_coordinate)?.unwrap_or(0.0);
        let kind = match fields.required("type")?.as_str() {
            Some("group") => {
                fields.allow_with(&["children"], COMMON_FIELDS)?;
                let children = fields.array("children")?;
                ids.insert(id.clone());
                NodeKind::Group {
                    children: self.nodes(children, &member(path, "children"), depth + 1, ids),
                }
            }
            Some(kind) => {
                let kind = parse_kind(&fields, kind)?;
                ids.insert(id.clone());
                kind
            }
            None => return Err(fields.error("type", "expected a node type string")),
        };
        Ok(Node {
            hidden: fields.optional("hidden", |v| v.as_bool().ok_or("expected boolean"))?.unwrap_or(false),
            locked: fields.optional("locked", |v| v.as_bool().ok_or("expected boolean"))?.unwrap_or(false),
            id,
            source_path: path.to_owned(),
            x,
            y,
            kind,
        })
    }

    fn validate_references(
        &mut self,
        nodes: &mut Vec<Node>,
        fragments: &mut BTreeMap<String, Vec<Node>>,
    ) {
        let mut invalid = BTreeSet::new();
        inspect_references(
            nodes,
            fragments,
            &mut invalid,
            &mut self.diagnostics,
            |_| None,
        );
        let mut complete = BTreeSet::new();
        let mut stack = Vec::new();
        for name in fragments.keys() {
            visit_fragment(
                name,
                fragments,
                &mut complete,
                &mut stack,
                &mut invalid,
                &mut self.diagnostics,
            );
        }
        remove_invalid_references(nodes, &invalid);
        for nodes in fragments.values_mut() {
            remove_invalid_references(nodes, &invalid);
        }
    }

    fn expand(
        &mut self,
        nodes: &[Node],
        fragments: &BTreeMap<String, Vec<Node>>,
        depth: usize,
        count: &mut usize,
    ) -> Vec<Node> {
        let mut expanded = Vec::new();
        for node in nodes {
            if *count == MAX_EXPANDED_NODES {
                if !self.expansion_limited {
                    self.expansion_limited = true;
                    self.diagnostics.push(Diagnostic::new(
                        &node.source_path,
                        format!("expanded node count exceeds {MAX_EXPANDED_NODES}"),
                    ));
                }
                break;
            }
            *count += 1;
            let target = match &node.kind {
                NodeKind::Group { children } => {
                    Some((children.as_slice(), member(&node.source_path, "children")))
                }
                NodeKind::Fragment { reference, .. } => Some((
                    fragments[reference].as_slice(),
                    member(&node.source_path, "ref"),
                )),
                _ => None,
            };
            let kind = if let Some((children, path)) = target {
                if depth == MAX_DEPTH && !children.is_empty() {
                    self.diagnostics.push(Diagnostic::new(
                        path,
                        format!("expanded node depth exceeds {MAX_DEPTH}"),
                    ));
                    if matches!(node.kind, NodeKind::Fragment { .. }) {
                        continue;
                    }
                }
                let children = if depth == MAX_DEPTH {
                    Vec::new()
                } else {
                    self.expand(children, fragments, depth + 1, count)
                };
                match &node.kind {
                    NodeKind::Group { .. } => NodeKind::Group { children },
                    NodeKind::Fragment { reference, .. } => NodeKind::Fragment {
                        reference: reference.clone(),
                        children,
                    },
                    _ => unreachable!(),
                }
            } else {
                node.kind.clone()
            };
            expanded.push(Node {
                hidden:node.hidden, locked:node.locked,
                kind,
                id: node.id.clone(),
                source_path: node.source_path.clone(),
                x: node.x,
                y: node.y,
            });
        }
        expanded
    }
}

fn parse_kind(fields: &Fields<'_>, kind: &str) -> Result<NodeKind, Diagnostic> {
    let allowed: &[&str] = match kind {
        "text" => &[
            "text",
            "data",
            "unit",
            "fallback",
            "size",
            "width",
            "color",
            "font",
            "align",
            "anchor",
            "precision",
            "labels",
        ],
        "rect" => &["width", "height", "color"],
        "polygon" => &["points", "color"],
        "video" => &["path", "width", "height", "fit"],
        "image" => &["path", "width", "height", "fit"],
        "progress" => &[
            "gauge","startAngle","endAngle","ticks","thickness","warning","alertColor","palette","caution","midColor","pointerColor","scaleLabels",
            "width",
            "height",
            "value",
            "data",
            "min",
            "max",
            "color",
            "background",
            "fallback",
            "radius",
            "direction",
        ],
        "line" => &["x2", "y2", "width", "color"],
        "arrow" => &["direction", "width", "height", "color"],
        "icon" => &["name", "size", "color"],
        "fragment" => &["ref"],
        _ => return Err(fields.error("type", format!("unknown node type `{kind}`"))),
    };
    fields.allow_with(allowed, COMMON_FIELDS)?;
    Ok(match kind {
        "text" => {
            let text = fields.optional("text", parse_text)?;
            let data = fields.optional("data", parse_data)?;
            if text.is_none() && data.is_none() {
                return Err(fields.error("text", "text or data is required"));
            }
            let mut labels = BTreeMap::new();
            if let Some(value) = fields.object.get("labels") {
                let path = member(fields.path, "labels");
                let entries = Fields::new(value, &path)?;
                if entries.object.len() > MAX_LABELS {
                    return Err(
                        fields.error("labels", format!("at most {MAX_LABELS} labels are allowed"))
                    );
                }
                for (key, value) in entries.object {
                    if key.is_empty() || key.len() > MAX_ID_BYTES {
                        return Err(entries.error(key, "label key must be between 1 and 64 bytes"));
                    }
                    let text = parse_text(value).map_err(|message| entries.error(key, message))?;
                    labels.insert(key.clone(), text);
                }
            }
            NodeKind::Text {
                text: text.unwrap_or_default(),
                data,
                labels,
                unit: fields.optional("unit", parse_text)?,
                fallback: fields.optional("fallback", parse_text)?,
                size: fields.optional("size", parse_dimension)?.unwrap_or(20.0),
                width: fields.optional("width", parse_dimension)?,
                color: fields.optional("color", parse_color)?.unwrap_or(WHITE),
                font: fields.optional("font", parse_font)?,
                align: fields
                    .optional("align", parse_align)?
                    .unwrap_or(Align::Left),
                anchor: fields.optional("anchor", parse_text_anchor)?.unwrap_or(TextAnchor::Top),
                precision: fields.optional("precision", parse_precision)?.unwrap_or(0),
            }
        }
        "rect" => NodeKind::Rect {
            width: fields.get("width", parse_dimension)?,
            height: fields.get("height", parse_dimension)?,
            color: fields.get("color", parse_color)?,
        },
        "polygon" => {
            let vertices = fields.array("points")?;
            if !(3..=MAX_POLYGON_POINTS).contains(&vertices.len()) {
                return Err(fields.error(
                    "points",
                    format!("expected 3 to {MAX_POLYGON_POINTS} vertices"),
                ));
            }
            let points_path = member(fields.path, "points");
            let mut points = Vec::with_capacity(vertices.len());
            for (index, vertex) in vertices.iter().enumerate() {
                let path = indexed(&points_path, index);
                let [x, y] = as_array(vertex, &path)? else {
                    return Err(Diagnostic::new(path, "expected exactly two coordinates"));
                };
                let x = parse_coordinate(x)
                    .map_err(|message| Diagnostic::new(indexed(&path, 0), message))?;
                let y = parse_coordinate(y)
                    .map_err(|message| Diagnostic::new(indexed(&path, 1), message))?;
                points.push([x, y]);
            }
            NodeKind::Polygon {
                points,
                color: fields.get("color", parse_color)?,
            }
        }
        "image" => NodeKind::Image {
            path: fields.get("path", parse_path)?,
            width: fields.get("width", parse_dimension)?,
            height: fields.get("height", parse_dimension)?,
            fit: fields.optional("fit", parse_fit)?.unwrap_or(Fit::Cover),
        },
        "video" => {
            let path = fields.get("path", parse_path)?;
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
                return Err(fields.error("path", "video source must be a local .mp4 file"));
            }
            NodeKind::Video {
                path,
                width: fields.get("width", parse_dimension)?,
                height: fields.get("height", parse_dimension)?,
                fit: fields.optional("fit", parse_fit)?.unwrap_or(Fit::Contain),
            }
        },
        "progress" => {
            let value = fields.optional("value", parse_number)?;
            let data = fields.optional("data", parse_data)?;
            if value.is_none() && data.is_none() {
                return Err(fields.error("value", "value or data is required"));
            }
            let min = fields.optional("min", parse_number)?.unwrap_or(0.0);
            let max = fields.optional("max", parse_number)?.unwrap_or(100.0);
            if max <= min || !(max - min).is_finite() {
                return Err(fields.error(
                    "max",
                    "max must be greater than min and their difference must be finite",
                ));
            }
            let width = fields.get("width", parse_dimension)?;
            let height = fields.get("height", parse_dimension)?;
            let radius = fields.optional("radius", parse_radius)?.unwrap_or(0.0);
            if radius > width.min(height) / 2.0 {
                return Err(fields.error("radius", "radius exceeds half the smaller dimension"));
            }
            let gauge = if let Some(style) = fields.optional("gauge",parse_text)? {
                if !matches!(style.as_str(),"ticks"|"arc"|"double"|"dots"|"needle"|"bars") {
                    return Err(fields.error("gauge", "unknown gauge style"));
                }
                let start = fields.optional("startAngle",parse_number)?.unwrap_or(-132.0);
                let end = fields.optional("endAngle",parse_number)?.unwrap_or(132.0);
                if start < -180.0 || end > 180.0 || end-start < 15.0 {
                    return Err(fields.error("endAngle","expected -180 <= start < end <= 180 with at least 15 degrees"));
                }
                let ticks = fields.optional("ticks", |v| v.as_u64().filter(|t|(8..=120).contains(t)).ok_or("expected integer 8..120"))?.unwrap_or(48);
                let thickness = fields.optional("thickness",parse_number)?.unwrap_or(12.0);
                if !(1.0..=48.0).contains(&thickness) { return Err(fields.error("thickness","expected 1..48 px")); }
                let palette=fields.optional("palette",parse_text)?.unwrap_or_else(||"solid".into());
                if !matches!(palette.as_str(),"solid"|"zones"|"gradient"){
                    return Err(fields.error("palette","expected solid, zones or gradient"));
                }
                let warning=fields.optional("warning",parse_number)?.unwrap_or(80.);
                let caution=fields.optional("caution",parse_number)?;
                if caution.is_some_and(|v|v>=warning){
                    return Err(fields.error("caution","预警值必须小于告警值"));
                }
                Some(Gauge {
                    palette,caution,warning,
                    mid:fields.optional("midColor",parse_color)?.unwrap_or(Color([255,195,78,255])),
                    pointer:fields.optional("pointerColor",parse_color)?,
                    labels:fields.optional("scaleLabels",|v|v.as_u64().filter(|n|*n<=10).ok_or("expected integer 0..10"))?.unwrap_or(0) as usize,
                    style, start, end, ticks:ticks as usize, thickness,

                    alert:fields.optional("alertColor",parse_color)?.unwrap_or(Color([255,119,91,255])),
                })
            } else {
                if ["startAngle","endAngle","ticks","thickness","warning","alertColor","palette","caution","midColor","pointerColor","scaleLabels"].iter().any(|k|fields.object.contains_key(*k)){
                    return Err(fields.error("gauge","gauge style required for gauge parameters"));
                }
                None
            };
            NodeKind::Progress {
                gauge,
                width,
                height,
                value,
                data,
                min,
                max,
                radius,
                color: fields.get("color", parse_color)?,
                background: fields.optional("background", parse_color)?,
                fallback: fields.optional("fallback", parse_number)?,
                direction: fields
                    .optional("direction", parse_direction)?
                    .unwrap_or(Direction::Right),
            }
        }
        "line" => NodeKind::Line {
            x2: fields.get("x2", parse_coordinate)?,
            y2: fields.get("y2", parse_coordinate)?,
            width: fields.optional("width", parse_dimension)?.unwrap_or(1.0),
            color: fields.get("color", parse_color)?,
        },
        "arrow" => NodeKind::Arrow {
            direction: fields.get("direction", parse_direction)?,
            width: fields.get("width", parse_dimension)?,
            height: fields.get("height", parse_dimension)?,
            color: fields.get("color", parse_color)?,
        },
        "icon" => NodeKind::Icon {
            name: fields.get("name", parse_id)?,
            size: fields.get("size", parse_dimension)?,
            color: fields.optional("color", parse_color)?.unwrap_or(WHITE),
        },
        "fragment" => NodeKind::Fragment {
            reference: fields.get("ref", parse_id)?,
            children: Vec::new(),
        },
        _ => unreachable!(),
    })
}

fn collect_references<'a>(nodes: &'a [Node], references: &mut Vec<(&'a str, &'a str)>) {
    for node in nodes {
        match &node.kind {
            NodeKind::Fragment { reference, .. } => references.push((&node.source_path, reference)),
            NodeKind::Group { children } => collect_references(children, references),
            _ => {}
        }
    }
}

fn inspect_references(
    nodes: &[Node],
    fragments: &BTreeMap<String, Vec<Node>>,
    invalid: &mut BTreeSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
    mut inspect_target: impl FnMut(&str) -> Option<String>,
) {
    let mut references = Vec::new();
    collect_references(nodes, &mut references);
    for (path, target) in references {
        let message = if fragments.contains_key(target) {
            inspect_target(target)
        } else {
            Some(format!("unknown fragment `{target}`"))
        };
        if let Some(message) = message {
            invalid.insert(path.to_owned());
            diagnostics.push(Diagnostic::new(member(path, "ref"), message));
        }
    }
}

fn visit_fragment<'a>(
    name: &'a str,
    fragments: &'a BTreeMap<String, Vec<Node>>,
    complete: &mut BTreeSet<&'a str>,
    stack: &mut Vec<&'a str>,
    invalid: &mut BTreeSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if complete.contains(name) {
        return;
    }
    stack.push(name);
    let mut references = Vec::new();
    collect_references(&fragments[name], &mut references);
    for (path, target) in references {
        let error = if let Some(first) = stack.iter().position(|&item| item == target) {
            let cycle = stack[first..].join(" -> ");
            Some(format!("fragment reference cycle: {cycle} -> {target}"))
        } else if fragments.contains_key(target) {
            visit_fragment(target, fragments, complete, stack, invalid, diagnostics);
            None
        } else {
            Some(format!("unknown fragment `{target}`"))
        };
        if let Some(error) = error {
            invalid.insert(path.to_owned());
            diagnostics.push(Diagnostic::new(member(path, "ref"), error));
        }
    }
    stack.pop();
    complete.insert(name);
}

fn remove_invalid_references(nodes: &mut Vec<Node>, invalid: &BTreeSet<String>) {
    nodes.retain_mut(|node| {
        if let NodeKind::Group { children } = &mut node.kind {
            remove_invalid_references(children, invalid);
        }
        !invalid.contains(&node.source_path)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_persisted_ffmpeg_selection_on_each_resolution() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("valkyrie-ffmpeg-setting-{}-{stamp}", std::process::id()));
        let settings = editor_settings_path(&root);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let first = root.join("first ffmpeg.exe");
        let second = root.join("second ffmpeg.exe");
        for path in [&first, &second] {
            std::fs::write(path, b"configuration fixture, never executed").unwrap();
        }
        let built_in = root.join("runtime").join("ffmpeg").join("ffmpeg.exe");
        std::fs::create_dir_all(built_in.parent().unwrap()).unwrap();
        std::fs::write(&built_in, b"bundled fixture, never executed").unwrap();
        assert!(ffmpeg_auto_candidate(&built_in, &root.canonicalize().unwrap()).is_none());
        assert_eq!(resolve_ffmpeg(&root, None, || vec![built_in.clone()]).unwrap(), built_in.canonicalize().unwrap());
        let write_setting = |path: &Path| {
            std::fs::write(&settings, serde_json::to_vec(&serde_json::json!({ "ffmpeg": path })).unwrap()).unwrap();
        };
        write_setting(&first);
        assert_eq!(resolve_ffmpeg(&root, None, || panic!("explicit setting must skip auto-detection")).unwrap(), first.canonicalize().unwrap());
        write_setting(&second);
        assert_eq!(resolve_ffmpeg(&root, None, || panic!("explicit setting must skip auto-detection")).unwrap(), second.canonicalize().unwrap());
        assert_eq!(resolve_ffmpeg(&root, Some(first.clone().into()), || panic!("explicit setting must skip auto-detection")).unwrap(), first.canonicalize().unwrap());
        let _ = std::fs::remove_dir_all(root);
    }
    use serde_json::json;

    #[test]
    fn text_anchor_defaults_to_legacy_top_and_rejects_invalid_values() {
        for (anchor, expected) in [("", Some(TextAnchor::Top)),
            (",\"anchor\":\"bottom\"", Some(TextAnchor::Bottom)),
            (",\"anchor\":\"sideways\"", None)] {
            let source = format!(r#"{{"version":1,"nodes":[{{"id":"t","type":"text","text":"A"{anchor}}}]}}"#);
            let report = parse_jsonc(&source).unwrap();
            if let Some(expected) = expected {
                assert!(report.diagnostics.is_empty());
                assert!(matches!(report.config.nodes[0].kind, NodeKind::Text { anchor, .. } if anchor == expected));
            } else {
                assert!(report.diagnostics.iter().any(|d| d.path == "$.nodes[0].anchor"));
            }
        }
    }

    #[test]
    fn jsonc_preserves_comment_markers_and_escapes_inside_strings() {
        let source = concat!(
            "\u{feff}",
            r##"{
            /* 多行
            注释 */ "version": 1,
            "nodes": [{"id":"a", "type":"text", "text":"https://x/*name*/\"\\",}, // comment
            ],
        }"##
        );
        let report = parse_jsonc(source).unwrap();
        assert!(report.diagnostics.is_empty());
        let NodeKind::Text { text, .. } = &report.config.nodes[0].kind else {
            panic!("expected text")
        };
        assert_eq!(text, "https://x/*name*/\"\\");
    }

    #[test]
    fn syntax_errors_keep_original_location_and_invalid_commas_stay_invalid() {
        let error = parse_jsonc("{\r\n  \"nodes\": [ /*").unwrap_err();
        assert_eq!((error.line, error.column), (Some(2), Some(14)));
        let error = parse_jsonc("/* comment */\n{\"version\": }").unwrap_err();
        assert_eq!((error.line, error.column), (Some(2), Some(13)));
        for malformed in ["[ , ]", "{ , }", "[1,,]", "[1 /* */ 2]", "[tru/**/e]"] {
            assert!(
                parse_jsonc(malformed).unwrap_err().line.is_some(),
                "{malformed}"
            );
        }
    }

    #[test]
    fn validates_version_and_envelope() {
        for (source, path) in [
            (r#"{"version":2,"nodes":[]}"#, "$.version"),
            (r#"{"version":"1","nodes":[]}"#, "$.version"),
            (r#"{"nodes":[]}"#, "$.version"),
            (r#"{"version":1,"nodes":{}}"#, "$.nodes"),
            (
                r#"{"version":1,"nodes":[],"mask":{"radius":0}}"#,
                "$.mask.radius",
            ),
        ] {
            assert_eq!(parse_jsonc(source).unwrap_err().path, path);
        }
    }

    #[test]
    fn all_node_types_deserialize_into_typed_values() {
        let source = r##"{
            "version":1, "mask":{"x":123,"radius":50}, "background":"#01020304",
            "nodes":[
                {"id":"a","type":"text","data":"cpu.temp","unit":"°C","fallback":"N/A","labels":{"true":"yes"}},
                {"id":"b","type":"rect","width":10,"height":20,"color":"#123456"},
                {"id":"c","type":"polygon","points":[[0,0],[1,1],[1,0]],"color":"#123456"},
                {"id":"d","type":"image","path":"../背景.png","width":10,"height":20,"fit":"fill"},
                {"id":"e","type":"progress","width":10,"height":20,"radius":5,"value":1,"color":"#123456"},
                {"id":"f","type":"line","x2":10,"y2":20,"color":"#123456"},
                {"id":"g","type":"arrow","direction":"left","width":10,"height":20,"color":"#123456"},
                {"id":"h","type":"icon","name":"cpu","size":8},
                {"id":"i","type":"group","children":[]},
                {"id":"j","type":"fragment","ref":"shared"}
            ],
            "fragments":{"shared":[{"id":"a","type":"text","text":"hi"}]}
        }"##;
        let report = parse_jsonc(source).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        assert_eq!(report.config.nodes.len(), 10);
        assert_eq!(report.config.background, Color([1, 2, 3, 4]));
        assert_eq!(report.config.mask.unwrap().radius, 50.0);
        let nodes = &report.config.nodes;
        assert!(
            matches!(&nodes[3].kind, NodeKind::Image { path, fit: Fit::Fill, .. } if path == Path::new("../背景.png"))
        );
        assert!(
            matches!(&nodes[9].kind, NodeKind::Fragment { children, .. } if children[0].source_path == "$.fragments.shared[0]")
        );
    }

    #[test]
    fn bad_nodes_are_local_and_report_precise_paths() {
        let source = r##"{"version":1,"nodes":[
            {"id":"g","type":"group","children":[
                {"id":"broken","type":"polygon","points":[[0,0],[1,false],[2,2]],"color":"#123456"},
                {"id":"a","type":"text","text":"ok"},
                {"id":"p","type":"progress","width":20,"height":2,"value":1,"min":5,"max":5,"color":"#123456"}
            ]},
            {"id":"a","type":"text","text":"duplicate"},
            {"id":"broken","type":"text","text":"ID still available"},
            {"id":"b","type":"image","path":"C:asset.png","width":1,"height":1},
            {"id":"c","type":"image","path":"assets\\NUL.png","width":1,"height":1}
        ]}"##;
        let report = parse_jsonc(source).unwrap();
        let paths: Vec<_> = report.diagnostics.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "$.nodes[0].children[0].points[1][1]",
                "$.nodes[0].children[2].max",
                "$.nodes[1].id",
                "$.nodes[3].path",
                "$.nodes[4].path"
            ]
        );
        assert_eq!(report.config.nodes.len(), 2);
        let NodeKind::Group { children } = &report.config.nodes[0].kind else {
            panic!("expected group")
        };
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, "a");
    }

    #[test]
    fn diagnoses_back_edges_unknown_targets_and_unused_self_cycles() {
        let report = parse_jsonc(r#"{"version":1,"nodes":[
            {"id":"a0","type":"fragment","ref":"a"},
            {"id":"a1","type":"fragment","ref":"a","x":10},
            {"id":"missing","type":"fragment","ref":"missing"}],
            "fragments":{
                "a":[{"id":"ab","type":"fragment","ref":"b"}],
                "b":[{"id":"bg","type":"group","children":[{"id":"ba","type":"fragment","ref":"a"},{"id":"visible","type":"text","text":"visible"}]}],
                "unused":[{"id":"self","type":"fragment","ref":"unused"}]
            }}"#).unwrap();
        let diagnostics = &report.diagnostics;
        assert_eq!(diagnostics.len(), 3);
        assert_eq!(diagnostics[0].path, "$.nodes[2].ref");
        assert_eq!(diagnostics[1].path, "$.fragments.b[0].children[0].ref");
        assert!(diagnostics[1].message.contains("a -> b -> a"));
        assert_eq!(diagnostics[2].path, "$.fragments.unused[0].ref");
        assert_eq!(report.config.nodes.len(), 2);
        for node in &report.config.nodes {
            let NodeKind::Fragment { children, .. } = &node.kind else {
                panic!("expected reference")
            };
            let NodeKind::Fragment { children, .. } = &children[0].kind else {
                panic!("expected nested reference")
            };
            let NodeKind::Group { children } = &children[0].kind else {
                panic!("expected group")
            };
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].id, "visible");
        }
    }

    #[test]
    fn bounds_document_source_count_and_group_depth() {
        assert!(
            parse_jsonc(&" ".repeat(MAX_CONFIG_BYTES + 1))
                .unwrap_err()
                .message
                .contains("bytes")
        );
        let nodes: Vec<_> = (0..=MAX_NODES)
            .map(|id| json!({"id":id.to_string(), "type":"text", "text":"x"}))
            .collect();
        let report = parse_jsonc(&json!({"version":1,"nodes":nodes}).to_string()).unwrap();
        assert_eq!(report.config.nodes.len(), MAX_NODES);
        assert!(report.diagnostics[0].message.contains("source node count"));
        let mut node = json!({"id":"leaf","type":"text","text":"x"});
        for index in 0..MAX_DEPTH {
            node = json!({"id":format!("group{index}"),"type":"group","children":[node]});
        }
        let report = parse_jsonc(&json!({"version":1,"nodes":[node]}).to_string()).unwrap();
        assert!(report.diagnostics[0].message.contains("node depth"));
    }

    #[test]
    fn bounds_fragment_expansion() {
        let mut fragments = BTreeMap::new();
        for index in 0..13 {
            let nodes = if index == 0 {
                json!([{"id":"leaf","type":"text","text":"x"}])
            } else {
                let target = format!("f{}", index - 1);
                json!([{"id":"left","type":"fragment","ref":target}, {"id":"right","type":"fragment","ref":target}])
            };
            fragments.insert(format!("f{index}"), nodes);
        }
        let source = json!({"version":1,"nodes":[{"id":"root","type":"fragment","ref":"f12"}],"fragments":fragments});
        let report = parse_jsonc(&source.to_string()).unwrap();
        assert_eq!(report.diagnostics.len(), 1);
        assert!(
            report.diagnostics[0]
                .message
                .contains("expanded node count")
        );
        fn count(nodes: &[Node]) -> usize {
            nodes
                .iter()
                .map(|node| match &node.kind {
                    NodeKind::Fragment { children, .. } => 1 + count(children),
                    _ => 1,
                })
                .sum()
        }
        assert_eq!(count(&report.config.nodes), MAX_EXPANDED_NODES);
    }

    #[test]
    fn file_errors_include_source_path() {
        let path = Path::new("missing-test-fixture.jsonc");
        let error = load_config(path).unwrap_err();
        assert_eq!(error.source.as_deref(), Some(path));
        assert_eq!(error.path, "$");
    }
}
