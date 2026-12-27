#![cfg_attr(not(test), windows_subsystem = "windows")]
#[path = "../../src/config.rs"]
mod config;
#[path = "../../src/config_render.rs"]
mod config_render;
#[path = "../../src/editor_hit.rs"]
mod editor_hit;
#[path = "../../src/editor/file_state.rs"]
mod file_state;
#[path = "../../src/applied_scene.rs"]
mod applied_scene;
#[path = "../../src/fonts.rs"]
mod fonts;
#[path = "../../src/hud.rs"]
mod hud;
#[path = "../../src/project_root.rs"]
mod project_root;
#[path = "../../src/telemetry.rs"]
mod telemetry;
mod sensor_review;
#[cfg(all(windows, feature = "sensor-review"))]
mod elevated_bridge;
mod pawnio;
#[cfg(windows)]
mod windows_user;
#[path = "../../src/video.rs"]
mod video;
mod preflight;
#[cfg(windows)]
mod desktop_support;
mod device_watch;
mod stream;
mod tray;
mod editor_lifecycle;
#[cfg(windows)]
mod webview_memory;

use applied_scene::{
    AppliedScene, MAX_IMAGE_BYTES, applied_scene_path, load_applied_scene, referenced_images,
    save_applied_scene,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use config::{Config, Node, NodeKind};
use config_render::ConfigRenderer;
use editor_hit::{EditorHitIndex, Hit, NodeHit, RenderedHits, SourceSpan};
use file_state::FileState;
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, ErrorKind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock, atomic::{AtomicU64, Ordering}},
};
use tauri::{AppHandle, Manager, State};

struct AppState(Mutex<Documents>);

#[derive(Default)]
struct DragState {
    next_token: u64,
    session: Option<(u64, DragSession)>,
}

struct DragController(Mutex<DragState>);

/// The Rust host owns both child processes, even without a WebView.
pub(crate) struct StreamControl(pub(crate) stream::Supervisor);

/// Guards tray-initiated quit requests. The frontend acknowledges receipt
/// immediately; an unresponsive visible editor may offer a native, explicit
/// fallback without silently discarding a draft.
#[derive(Default)]
pub(crate) struct TrayQuitState(AtomicU64);

impl TrayQuitState {
    pub(crate) fn arm(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) fn ack(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn is_current(&self, token: u64) -> bool {
        self.0.load(Ordering::SeqCst) == token
    }
}

#[derive(Default, Serialize, Deserialize)]
struct EditorSettings {
    ffmpeg: Option<String>,
}

fn save_ffmpeg_setting(root: &Path, path: &Path) -> Result<(), String> {
    let settings = EditorSettings { ffmpeg: Some(path.display().to_string()) };
    let encoded = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    file_state::save_editor_settings(&config::editor_settings_path(root), &encoded)
        .map_err(|error| error.to_string())
}

#[derive(Default)]
struct Documents {
    opened: BTreeMap<String, OpenDocument>,
    active: String,
}

impl Documents {
    fn open(&mut self, file: FileState) -> Document {
        let doc = OpenDocument::new(file);
        let out = doc.document();
        self.release_inactive_preview(&out.path);
        self.opened.insert(out.path.clone(), doc);
        self.active.clone_from(&out.path);
        out
    }

    fn release_inactive_preview(&mut self, next: &str) {
        if self.active != next {
            if let Some(previous) = self.opened.get_mut(&self.active) {
                // Re-selecting already rebuilds from the document, so there is
                // no reason to keep the old canvas, assets or FFmpeg alive.
                previous.preview = None;
            }
        }
    }

    fn select(&mut self, path: &str) -> Result<Document, String> {
        if !self.opened.contains_key(path) {
            return Err("请先打开此配置".into());
        }
        self.release_inactive_preview(path);
        let doc = self.opened.get_mut(path).expect("known document");
        doc.preview = None;
        self.active = path.to_owned();
        Ok(doc.document())
    }

    fn active_mut(&mut self) -> Result<&mut OpenDocument, String> {
        self.opened.get_mut(&self.active).ok_or_else(|| "请先打开配置".into())
    }

    fn active(&self) -> Option<&OpenDocument> {
        self.opened.get(&self.active)
    }
}

struct OpenDocument {
    file: FileState,
    preview: Option<Arc<PreviewSnapshot>>,
}

struct PreviewSnapshot {
    text: String,
    index: EditorHitIndex,
    images: BTreeMap<PathBuf, RgbaImage>,
    videos: video::FrameSources,
    renderer: ConfigRenderer,
    telemetry: RwLock<hud::HudState>,
}

struct PreparedDraft {
    index: EditorHitIndex,
    images: BTreeMap<PathBuf, RgbaImage>,
    videos: video::FrameSources,
    renderer: ConfigRenderer,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Serialize)]
struct Document {
    path: String,
    text: String,
    saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
}

#[derive(Serialize)]
struct Range {
    start: usize,
    end: usize,
}

#[derive(Serialize)]
struct Diagnostic {
    severity: &'static str,
    message: String,
    range: Option<Range>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    png_base64: Option<String>,
    diagnostics: Vec<Diagnostic>,
    has_video: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DragFrame {
    png_base64: String,
    bounds: Option<[f64; 4]>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DragStart {
    token: u64,
    node_path: String,
    origin: [f32; 2],
    bounds: editor_hit::PixelBounds,
    route: Vec<String>,
    kind: String,
    anchor: String,
    movable: bool,
    resizable: bool,
    resize_kind: String,
    reason: String,
}

/// A drag is authorised for the document it started in; later moves carry only
/// this token, never a caller-chosen path or text.
struct DragSession {
    path: String,
    /// Text the gesture started from.
    text: String,
    /// Latest text this gesture produced; the document preview must match it.
    current: String,
    node_path: String,
    origin: [f32; 2],
    /// "move" or "resize".
    mode: &'static str,
    /// Schema type of the addressed node, e.g. `rect`.
    kind: String,
    /// Start box in canvas pixels, used for the round-panel bound check.
    start_box: [f64; 4],
    telemetry: hud::HudState,
    parent_origin: [f32; 2],
    movable: bool,
    resizable: bool,
    /// Effective circle for this document, captured when the gesture began.
    circle: (f64, f64, f64),
}

#[derive(Serialize)]
struct HitResult {
    range: Range,
    label: String,
    #[serde(rename = "nodePath")]
    node_path: String,
    #[serde(rename = "route")]
    route: Vec<String>,
    #[serde(rename = "origin")]
    origin: [f32; 2],
    #[serde(rename = "resizable")]
    resizable: bool,
    #[serde(rename = "kind")]
    kind: String,
    #[serde(rename = "anchor")]
    anchor: String,
    point: [u32; 2],
    #[serde(flatten)]
    coverage: editor_hit::NodeCoverage,
}


/// Byte ranges of the target node's own `x`/`y` values, taken from the parser
/// so comments, exponents and decimals cannot be misread.
#[derive(Debug, Default)]
struct XySpans {
    x: Option<std::ops::Range<usize>>,
    y: Option<std::ops::Range<usize>>,
}

fn count_key(text: &str, key: &str) -> usize {
    text.match_indices(&format!("\"{key}\"")).count()
}

fn node_xy_spans(index: &EditorHitIndex, path: &str, text: &str) -> Option<XySpans> {
    // A duplicated member is last-wins in the parser; refuse to edit a layout
    // that cannot be located unambiguously.
    let object = index.span(path)?;
    let slice = text.get(object.start.byte..object.end.byte)?;
    let keys = decoded_object_keys(slice, slice);
    let coord = |key: &str| -> Option<Option<std::ops::Range<usize>>> {
        match keys.iter().filter(|k| k.as_str() == key).count() {
            0 if index.span(&format!("{path}.{key}")).is_none() => Some(None),
            1 => {
                let span = index.span(&format!("{path}.{key}"))?;
                let range = span.start.byte..span.end.byte;
                text.get(range.clone())?.parse::<f64>().ok()?.is_finite().then_some(Some(range))
            }
            _ => None,
        }
    };
    Some(XySpans { x: coord("x")?, y: coord("y")? })
}

fn format_coordinate(value: f64) -> String {
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value.round() as i64)
    } else {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Rewrite only the target node's `x`/`y` literals. Anything else, including
/// comments, other elements and formatting, stays byte-identical.
fn move_node_in_text(text: &str, path: &str, target_x: f64, target_y: f64) -> Result<String, String> {
    if !target_x.is_finite() || !target_y.is_finite() {
        return Err("目标坐标必须是有限数字".into());
    }
    let index = EditorHitIndex::parse(text).map_err(|d| d.to_string())?;
    let spans = node_xy_spans(&index, path, text)
        .ok_or_else(|| "无法从解析结果定位该元素的 x/y".to_string())?;
    let object = index.span(path).ok_or("无法定位元素对象")?;
    let insert_at = object.start.byte + 1;
    let mut inserted = String::new();
    let mut edits = Vec::new();
    for (key, range, target) in [("x", spans.x, target_x), ("y", spans.y, target_y)] {
        let old = range.as_ref().map_or(0.0, |r| text[r.clone()].parse::<f64>().expect("validated coordinate"));
        if (old - target).abs() < f64::EPSILON { continue; }
        let value = format_coordinate(target);
        if value.parse::<f64>().ok() == Some(old) { continue; }
        if let Some(range) = range {
            edits.push((range, value));
        } else {
            inserted.push_str(&format!("\"{key}\": {value}, "));
        }
    }
    if !inserted.is_empty() { edits.push((insert_at..insert_at, inserted)); }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = text.to_owned();
    for (range, value) in edits {
        out.replace_range(range, &value);
    }
    Ok(out)
}



fn node_kind_name(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Text { .. } => "text",
        NodeKind::Rect { .. } => "rect",
        NodeKind::Polygon { .. } => "polygon",
        NodeKind::Image { .. } => "image",
        NodeKind::Video { .. } => "video",
        NodeKind::Progress { .. } => "progress",
        NodeKind::Line { .. } => "line",
        NodeKind::Arrow { .. } => "arrow",
        NodeKind::Icon { .. } => "icon",
        NodeKind::Group { .. } => "group",
        NodeKind::Fragment { .. } => "fragment",
    }
}

fn find_node<'a>(nodes: &'a [Node], path: &str) -> Option<&'a Node> {
    for node in nodes {
        if node.source_path == path {
            return Some(node);
        }
        let children: &[Node] = match &node.kind {
            NodeKind::Group { children } | NodeKind::Fragment { children, .. } => children,
            _ => continue,
        };
        if let Some(found) = find_node(children, path) {
            return Some(found);
        }
    }
    None
}

const PANEL_CX: f64 = 240.0;
const PANEL_CY: f64 = 240.0;
const PANEL_R: f64 = 220.0;
const MAX_DIMENSION: f64 = 16384.0;

/// Circle a gesture must respect: the configured mask when it is tighter than
/// the physical panel. A missing or disabled mask never loosens the panel.
fn gesture_circle(config: &Config) -> (f64, f64, f64) {
    match &config.mask {
        Some(mask) => {
            let cx = f64::from(mask.x);
            let cy = f64::from(mask.y);
            let r = f64::from(mask.radius).min(PANEL_R);
            (cx, cy, r)
        }
        None => (PANEL_CX, PANEL_CY, PANEL_R),
    }
}

fn panel_circle() -> (f64, f64, f64) {
    (PANEL_CX, PANEL_CY, PANEL_R)
}

/// A box may only occupy the intersection of the configured mask and the
/// physical panel, so an offset mask cannot push content off the glass.
fn box_inside_panel(box_: [f64; 4], circle: (f64, f64, f64)) -> bool {
    box_inside_circle(box_, circle) && box_inside_circle(box_, panel_circle())
}

/// True when the whole box stays inside the effective circle.
fn box_inside_circle(box_: [f64; 4], circle: (f64, f64, f64)) -> bool {
    let [x, y, w, h] = box_;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return false;
    }
    let (cx, cy, r) = circle;
    [(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
        .iter()
        .all(|(px, py)| {
            let dx = px - cx;
            let dy = py - cy;
            (dx * dx + dy * dy).sqrt() <= r + 1.0e-6
        })
}

/// Byte ranges of the node's own size members, plus the values they hold.
#[derive(Debug, Clone)]
struct SizeFields {
    kind: &'static str,
    width: Option<std::ops::Range<usize>>,
    height: Option<std::ops::Range<usize>>,
    size: Option<std::ops::Range<usize>>,
    width_value: f64,
    height_value: f64,
    size_value: f64,
    radius_value: f64,
}

fn span_of(index: &EditorHitIndex, text: &str, path: &str, key: &str) -> Option<(std::ops::Range<usize>, f64)> {
    let span = index.span(&format!("{path}.{key}"))?;
    let raw = text.get(span.start.byte..span.end.byte)?;
    let value = raw.parse::<f64>().ok()?;
    value.is_finite().then(|| (span.start.byte..span.end.byte, value))
}


fn skip_ws_and_comments(bytes: &[u8], mut index: usize) -> usize {
    loop {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        return index;
    }
}

/// Keys of the object literal at `path`, decoded with the same JSON string
/// rules the parser uses. A key that appears twice makes the member ambiguous.
fn decoded_object_keys(text: &str, object: &str) -> Vec<String> {
    let bytes = object.as_bytes();
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if matches!(bytes.get(index + 1), Some(b'/' | b'*')) => {
                index = skip_ws_and_comments(bytes, index);
            }
            b'{' | b'[' => {
                depth += 1;
                index += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                index += 1;
            }
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
                if depth == 1 {
                    // A key is a string immediately followed by ':'
                    let mut probe = index;
                    while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
                        probe += 1;
                    }
                    // JSONC allows comments between a key and its colon.
                    probe = skip_ws_and_comments(bytes, probe);
                    if probe < bytes.len() && bytes[probe] == b':' {
                        if let Ok(decoded) = serde_json::from_str::<String>(&object[start..index]) {
                            keys.push(decoded);
                        }
                    }
                }
            }
            _ => index += 1,
        }
    }
    keys
}

fn object_member_value_start(object: &str, key: &str) -> Option<usize> {
    let bytes = object.as_bytes();
    let mut index = skip_ws_and_comments(bytes, 0);
    if bytes.get(index) != Some(&b'{') { return None; }
    index += 1;
    loop {
        index = skip_ws_and_comments(bytes, index);
        if bytes.get(index) == Some(&b'}') { return None; }
        if bytes.get(index) != Some(&b'"') { return None; }
        let start = index;
        index += 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index = (index + 2).min(bytes.len()),
                b'"' => { index += 1; break; },
                _ => index += 1,
            }
        }
        let member_key = serde_json::from_str::<String>(object.get(start..index)?).ok()?;
        index = skip_ws_and_comments(bytes, index);
        if bytes.get(index) != Some(&b':') { return None; }
        index = skip_ws_and_comments(bytes, index + 1);
        if member_key == key { return Some(index); }
        index = value_end(bytes, index)?;
        index = skip_ws_and_comments(bytes, index);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b'}') => return None,
            _ => return None,
        }
    }
}

fn value_end(bytes: &[u8], mut index: usize) -> Option<usize> {
    index = skip_ws_and_comments(bytes, index);
    match *bytes.get(index)? {
        b'"' => {
            index += 1;
            while index < bytes.len() {
                match bytes[index] {
                    b'\\' => index = (index + 2).min(bytes.len()),
                    b'"' => return Some(index + 1),
                    _ => index += 1,
                }
            }
            None
        }
        b'{' | b'[' => {
            let mut stack = vec![if bytes[index] == b'{' { b'}' } else { b']' }];
            index += 1;
            let mut in_string = false;
            while index < bytes.len() {
                let byte = bytes[index];
                if in_string {
                    match byte {
                        b'\\' => index = (index + 2).min(bytes.len()),
                        b'"' => { in_string = false; index += 1; },
                        _ => index += 1,
                    }
                    continue;
                }
                match byte {
                    b'"' => { in_string = true; index += 1; },
                    b'{' => { stack.push(b'}'); index += 1; },
                    b'[' => { stack.push(b']'); index += 1; },
                    b'}' | b']' if stack.last() == Some(&byte) => {
                        stack.pop(); index += 1;
                        if stack.is_empty() { return Some(index); }
                    }
                    _ => index += 1,
                }
            }
            None
        }
        _ => {
            while index < bytes.len() && !matches!(bytes[index], b',' | b'}' | b']') { index += 1; }
            let mut end = index;
            while end > 0 && bytes[end - 1].is_ascii_whitespace() { end -= 1; }
            (end > 0).then_some(end)
        }
    }
}

fn insert_object_member(object: &str, key: &str, value: &str) -> Result<String, String> {
    let close = object.rfind('}').ok_or("节点不是 JSON 对象")?;
    let prefix = &object[..close];
    let has_members = decoded_object_keys(object, object).len() > 0;
    let mut out = String::with_capacity(object.len() + key.len() + value.len() + 12);
    out.push_str(prefix);
    if has_members {
        if !prefix.trim_end().ends_with(',') { out.push(','); }
    }
    out.push_str(&format!("\"{key}\":{value}"));
    out.push_str(&object[close..]);
    Ok(out)
}

fn node_object_has_duplicate(index: &EditorHitIndex, text: &str, path: &str, keys: &[&str]) -> bool {
    let Some(object) = index.span(path) else {
        return true;
    };
    let Some(slice) = text.get(object.start.byte..object.end.byte) else {
        return true;
    };
    let decoded = decoded_object_keys(slice, slice);
    keys.iter()
        .any(|key| decoded.iter().filter(|seen| seen.as_str() == *key).count() > 1)
}

/// Which size members a node exposes, or `None` when this element cannot be resized.
fn node_size_fields(index: &EditorHitIndex, text: &str, path: &str, kind: &str) -> Option<SizeFields> {
    let size_kind = match kind {
        "rect" | "progress" => "independent",
        "image" | "video" | "arrow" => "uniform",
        "text" | "icon" => "single",
        _ => return None,
    };
    let mut keys = vec!["width", "height", "size"];
    if kind == "text" || kind == "icon" {
        keys.push("size");
    }
    if node_object_has_duplicate(index, text, path, &keys) {
        return None;
    }
    let width = span_of(index, text, path, "width");
    let height = span_of(index, text, path, "height");
    let size = span_of(index, text, path, "size");
    let radius = span_of(index, text, path, "radius").map(|(_, v)| v).unwrap_or(0.0);
    match size_kind {
        "single" => {
            let (range, value) = size?;
            Some(SizeFields {
                kind: "single",
                width: None,
                height: None,
                size: Some(range),
                width_value: width.as_ref().map_or(0.0, |(_, value)| *value),
                height_value: height.as_ref().map_or(0.0, |(_, value)| *value),
                size_value: value,
                radius_value: radius,
            })
        }
        _ => {
            let (wr, wv) = width?;
            let (hr, hv) = height?;
            Some(SizeFields {
                kind: size_kind,
                width: Some(wr),
                height: Some(hr),
                size: None,
                width_value: wv,
                height_value: hv,
                size_value: 0.0,
                radius_value: radius,
            })
        }
    }
}

fn replace_ranges(text: &str, edits: &mut Vec<(std::ops::Range<usize>, String)>) -> String {
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = text.to_owned();
    for (range, value) in edits.drain(..) {
        out.replace_range(range, &value);
    }
    out
}

fn node_source_value(node: &Node) -> serde_json::Value {
    let mut value = match &node.kind {
        NodeKind::Text{text,data,unit,fallback,size,width,color,font,align,anchor,precision,labels} => serde_json::json!({"type":"text","text":text,"data":data,"unit":unit,"fallback":fallback,"size":size,"width":width,"color":color_hex(*color),"font":font,"align":format!("{align:?}").to_lowercase(),"anchor":format!("{anchor:?}").to_lowercase(),"precision":precision,"labels":labels}),
        NodeKind::Rect{width,height,color}=>serde_json::json!({"type":"rect","width":width,"height":height,"color":color_hex(*color)}),
        NodeKind::Polygon{points,color}=>serde_json::json!({"type":"polygon","points":points,"color":color_hex(*color)}),
        NodeKind::Image{path,width,height,fit}=>serde_json::json!({"type":"image","path":path,"width":width,"height":height,"fit":format!("{fit:?}").to_lowercase()}),
        NodeKind::Video{path,width,height,fit}=>serde_json::json!({"type":"video","path":path,"width":width,"height":height,"fit":format!("{fit:?}").to_lowercase()}),
        NodeKind::Progress{width,height,value,data,min,max,color,background,fallback,radius,direction,..}=>serde_json::json!({"type":"progress","width":width,"height":height,"value":value,"data":data,"min":min,"max":max,"color":color_hex(*color),"background":background.map(color_hex),"fallback":fallback,"radius":radius,"direction":format!("{direction:?}").to_lowercase()}),
        NodeKind::Line{x2,y2,width,color}=>serde_json::json!({"type":"line","x2":x2,"y2":y2,"width":width,"color":color_hex(*color)}),
        NodeKind::Arrow{direction,width,height,color}=>serde_json::json!({"type":"arrow","direction":format!("{direction:?}").to_lowercase(),"width":width,"height":height,"color":color_hex(*color)}),
        NodeKind::Icon{name,size,color}=>serde_json::json!({"type":"icon","name":name,"size":size,"color":color_hex(*color)}),
        NodeKind::Group{children}=>serde_json::json!({"type":"group","children":children.iter().map(node_source_value).collect::<Vec<_>>()}),
        NodeKind::Fragment{reference,..}=>serde_json::json!({"type":"fragment","ref":reference}),
    };
    if let NodeKind::Progress{gauge:Some(spec),..}=&node.kind {
        value["gauge"]=serde_json::json!(spec.style);
        value["startAngle"]=serde_json::json!(spec.start);
        value["endAngle"]=serde_json::json!(spec.end);
        value["thickness"]=serde_json::json!(spec.thickness);
        value["ticks"]=serde_json::json!(spec.ticks);
        value["warning"]=serde_json::json!(spec.warning);
        value["palette"]=serde_json::json!(spec.palette);
        value["scaleLabels"]=serde_json::json!(spec.labels);
        value["caution"]=serde_json::json!(spec.caution);
        value["midColor"]=serde_json::json!(color_hex(spec.mid));
        value["pointerColor"]=serde_json::json!(spec.pointer.map(color_hex));
        value["alertColor"]=serde_json::json!(color_hex(spec.alert));
    }
    if node.hidden {value["hidden"]=true.into();}
    if node.locked {value["locked"]=true.into();}
    value["id"]=serde_json::json!(node.id);value["x"]=serde_json::json!(node.x);value["y"]=serde_json::json!(node.y);value
}

fn color_hex(color: config::Color) -> String { format!("#{:02X}{:02X}{:02X}{:02X}",color.0[0],color.0[1],color.0[2],color.0[3]) }

#[derive(Serialize)]
#[serde(rename_all="camelCase")]
struct GraphEntry { path:String,route:Vec<String>,id:String,kind:&'static str,depth:usize,index:usize,siblings:usize,x:f32,y:f32,fields:serde_json::Value }

#[derive(Serialize)]
#[serde(rename_all="camelCase")]
struct GraphModel { nodes:Vec<GraphEntry>, diagnostics:Vec<String>, background_media:Option<serde_json::Value> }

fn graph_entries(nodes:&[Node],depth:usize,ancestors:&mut Vec<String>,out:&mut Vec<GraphEntry>){
    for (index,node) in nodes.iter().enumerate(){
        let value=node_source_value(node);
        let fields=value.as_object().map(|o|{let mut m=o.clone();m.remove("id");m.remove("type");m.remove("x");m.remove("y");serde_json::Value::Object(m)}).unwrap_or_default();
        out.push(GraphEntry{path:node.source_path.clone(),route:ancestors.clone(),id:node.id.clone(),kind:node_kind_name(&node.kind),depth,index,siblings:nodes.len(),x:node.x,y:node.y,fields});
        if let NodeKind::Group{children}|NodeKind::Fragment{children,..}=&node.kind{
            ancestors.push(node.source_path.clone());
            graph_entries(children,depth+1,ancestors,out);
            ancestors.pop();
        }
    }
}

fn object_member_key_start(object: &str, key: &str) -> Option<usize> {
    let bytes = object.as_bytes();
    let mut index = skip_ws_and_comments(bytes, 0);
    if bytes.get(index) != Some(&b'{') { return None; }
    index += 1;
    loop {
        index = skip_ws_and_comments(bytes, index);
        if bytes.get(index) != Some(&b'"') { return None; }
        let start = index;
        index += 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index = (index + 2).min(bytes.len()),
                b'"' => { index += 1; break; }
                _ => index += 1,
            }
        }
        let member_key = serde_json::from_str::<String>(object.get(start..index)?).ok()?;
        index = skip_ws_and_comments(bytes, index);
        if bytes.get(index) != Some(&b':') { return None; }
        index = skip_ws_and_comments(bytes, index + 1);
        if member_key == key { return Some(start); }
        index = value_end(bytes, index)?;
        index = skip_ws_and_comments(bytes, index);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b'}') => return None,
            _ => return None,
        }
    }
}

fn remove_object_member(object: &str, start: usize, end: usize) -> String {
    let bytes = object.as_bytes();
    let mut after = end;
    while after < bytes.len() && bytes[after].is_ascii_whitespace() { after += 1; }
    if bytes.get(after) == Some(&b',') {
        return format!("{}{}", &object[..start], &object[after + 1..]);
    }
    let mut before = start;
    while before > 0 && bytes[before - 1].is_ascii_whitespace() { before -= 1; }
    if before > 0 && bytes[before - 1] == b',' {
        return format!("{}{}", &object[..before - 1], &object[end..]);
    }
    format!("{}{}", &object[..start], &object[end..])
}

fn update_graph_property(text:&str,path:&str,key:&str,value:Option<&serde_json::Value>)->Result<String,String>{
    let index=EditorHitIndex::parse(text).map_err(|e|e.to_string())?;let node=find_node(&index.report().config.nodes,path).ok_or("元素已不存在")?;let path=node.source_path.clone();
    if selection::protected(&index,&path) && !matches!(key,"hidden"|"locked"){return Err("请先解锁图层".into())}
    let allowed=matches!(key,"hidden"|"locked") || match node_kind_name(&node.kind){"text"=>matches!(key,"x"|"y"|"text"|"data"|"unit"|"fallback"|"size"|"width"|"color"|"font"|"align"|"anchor"|"precision"|"labels"),"rect"=>matches!(key,"x"|"y"|"width"|"height"|"color"),"polygon"=>matches!(key,"x"|"y"|"points"|"color"),"image"|"video"=>matches!(key,"x"|"y"|"path"|"width"|"height"|"fit"),"progress"=>matches!(key,"gauge"|"ticks"|"thickness"|"startAngle"|"endAngle"|"warning"|"alertColor"|"palette"|"scaleLabels"|"caution"|"midColor"|"pointerColor"|"x"|"y"|"width"|"height"|"value"|"data"|"min"|"max"|"color"|"background"|"fallback"|"radius"|"direction"),"line"=>matches!(key,"x"|"y"|"x2"|"y2"|"width"|"color"),"arrow"=>matches!(key,"x"|"y"|"direction"|"width"|"height"|"color"),"icon"=>matches!(key,"x"|"y"|"name"|"size"|"color"),"group"|"fragment"=>matches!(key,"x"|"y"),_=>false};
    if !allowed{return Err("该节点不支持此属性".into());}let span=index.span(&path).ok_or("元素源范围缺失")?;let object=text.get(span.start.byte..span.end.byte).ok_or("元素源范围无效")?;
    let keys=decoded_object_keys(object,object);if keys.iter().filter(|k|k.as_str()==key).count()>1{return Err("重复属性无法安全更新".into());}
    let encoded=value.map(serde_json::to_string).transpose().map_err(|e|e.to_string())?;
    let updated=if let Some(start)=object_member_value_start(object,key){let end=value_end(object.as_bytes(),start).ok_or("属性范围无效")?;match encoded{Some(v)=>format!("{}{}{}",&object[..start],v,&object[end..]),None=>{let member_start=object_member_key_start(object,key).ok_or("属性起始范围无效")?;remove_object_member(object,member_start,end)}}}else if let Some(v)=encoded{insert_object_member(object,key,&v)?}else{return Ok(text.to_owned())};
    let mut out=text.to_owned();out.replace_range(span.start.byte..span.end.byte,&updated);let report=config::parse_jsonc(&out).map_err(|e|e.to_string())?;if let Some(d)=report.diagnostics.first(){return Err(d.to_string());}Ok(out)
}

fn remove_graph_node(text:&str,path:&str)->Result<String,String>{let index=EditorHitIndex::parse(text).map_err(|e|e.to_string())?;if selection::protected(&index,path){return Err("请先解锁图层".into())}let node=find_node(&index.report().config.nodes,path).ok_or("元素已不存在")?;if selection::has_locked_child(node){return Err("组内包含锁定图层，请先解锁".into())}let path=node.source_path.clone();if path.starts_with("$.fragments"){return Err("共享片段定义被多个实例引用，请在 JSONC 中编辑".into());}let span=index.span(&path).ok_or("元素范围缺失")?;let bytes=text.as_bytes();let mut start=span.start.byte;let mut end=span.end.byte;let mut next=end;while next<bytes.len()&&bytes[next].is_ascii_whitespace(){next+=1;}if bytes.get(next)==Some(&b','){end=next+1;}else{while start>0&&bytes[start-1].is_ascii_whitespace(){start-=1;}if start>0&&bytes[start-1]==b','{start-=1;}}let mut out=text.to_owned();out.replace_range(start..end,"");let checked=EditorHitIndex::parse(&out).map_err(|e|e.to_string())?;if let Some(d)=checked.report().diagnostics.first(){return Err(d.to_string());}Ok(out)}

fn background_media_info(node: &Node) -> Option<serde_json::Value> {
    let (kind, path) = match &node.kind {
        NodeKind::Image {path,..} => ("image",path),
        NodeKind::Video {path,..} => ("video",path),
        _ => return None,
    };
    Some(serde_json::json!({"type":kind,"path":path.to_str()?}))
}

/// Edit only the single root setting. Keep any surrounding JSONC comments,
/// indentation and unrelated user changes untouched.
fn write_background_media(text: &str, next: Option<&serde_json::Value>) -> Result<String,String> {
    let report = config::parse_jsonc(text).map_err(|e| e.to_string())?;
    if let Some(error) = report.diagnostics.first() { return Err(error.to_string()); }
    let bytes = text.as_bytes();
    let start = skip_ws_and_comments(bytes,0);
    let end = value_end(bytes,start).ok_or("无法确定布局 JSONC 范围")?;
    let root = text.get(start..end).ok_or("布局根范围无效")?;
    if decoded_object_keys(root,root).iter().filter(|key| *key=="backgroundMedia").count() > 1 {
        return Err("布局中有多个背景字段，请先保留一个".into());
    }
    let key = "backgroundMedia";
    let encoded = serde_json::to_string(&next).map_err(|e| e.to_string())?;
    let result = if let Some(at) = object_member_value_start(root,key) {
        let until = value_end(root.as_bytes(),at).ok_or("背景字段范围无效")?;
        format!("{}{}{}",&text[..start+at],encoded,&text[start+until..])
    } else if next.is_some() {
        if bytes.get(start)!=Some(&b'{') { return Err("布局根不是对象".into()); }
        // Insert before the first property, including if the last property
        // was followed by comments/a trailing comma.
        format!("{}\n  \"{key}\": {encoded},{}",&text[..start+1],&text[start+1..])
    } else {
        return Ok(text.to_owned());
    };
    let final_report = config::parse_jsonc(&result).map_err(|e| e.to_string())?;
    if let Some(error) = final_report.diagnostics.first() { Err(error.to_string()) } else { Ok(result) }
}

/// Patch only the existing background object's view subfield. Reset is an
/// explicit default value so comments next to the old value survive intact.
fn write_background_view(text: &str, view: config::BackgroundView) -> Result<String,String> {
    if !view.valid() { return Err("Invalid background framing".into()); }
    let parsed = config::parse_jsonc(text).map_err(|error| error.to_string())?;
    if let Some(error) = parsed.diagnostics.first() { return Err(error.to_string()); }
    if parsed.config.background_media.is_none() { return Err("请先设置全屏背景".into()); }
    if parsed.config.background_view == view { return Ok(text.to_owned()); }
    let bytes = text.as_bytes();
    let start = skip_ws_and_comments(bytes, 0);
    let end = value_end(bytes, start).ok_or("布局 JSONC 范围无效")?;
    let root = text.get(start..end).ok_or("布局根范围无效")?;
    let one = |object: &str, key: &str| decoded_object_keys(object, object).iter().filter(|k| **k == key).count();
    if one(root, "backgroundMedia") != 1 { return Err("布局必须有唯一的全屏背景".into()); }
    let at = start + object_member_value_start(root, "backgroundMedia").ok_or("找不到背景位置")?;
    let end = value_end(bytes,at).ok_or("背景范围无效")?;
    let media = text.get(at..end).ok_or("背景范围无效")?;
    if one(media, "view") > 1 { return Err("请先保留唯一的背景取景字段".into()); }
    let encoded = serde_json::to_string(&view).map_err(|e| e.to_string())?;
    let mut draft = text.to_owned();
    if let Some(view_at) = object_member_value_start(media, "view") {
        let view_at = at+view_at;
        let view_end = value_end(bytes,view_at).ok_or("背景取景范围无效")?;
        draft.replace_range(view_at..view_end,&encoded);
    } else {
        if bytes.get(at) != Some(&b'{') { return Err("背景不是对象".into()); }
        draft.insert_str(at+1, &format!(r#""view":{encoded},"#));
    }
    let checked = config::parse_jsonc(&draft).map_err(|e| e.to_string())?;
    if let Some(error) = checked.diagnostics.first() { return Err(error.to_string()); }
    Ok(draft)
}

fn promote_background_media(text: &str, node_path: &str) -> Result<String,String> {
    if node_path.starts_with("$.fragments") { return Err("共享片段中的元素不能直接移为背景，请先单独导入".into()); }
    let index=EditorHitIndex::parse(text).map_err(|e|e.to_string())?;
    let node=find_node(&index.report().config.nodes,node_path).ok_or("元素已不存在")?;
    let media=background_media_info(node).ok_or("只能把图片或视频设为背景")?;
    let without=remove_graph_node(text,node_path)?;
    write_background_media(&without,Some(&media))
}

fn sibling_nodes<'a>(nodes:&'a [Node],path:&str)->Option<&'a [Node]>{
    if nodes.iter().any(|node|node.source_path==path){return Some(nodes);}
    for node in nodes{
        let children=match &node.kind{NodeKind::Group{children}=>children,NodeKind::Fragment{..}=>continue,_=>continue};
        if let Some(found)=sibling_nodes(children,path){return Some(found);}
    }
    None
}

fn reorder_graph_node(text:&str,path:&str,direction:&str)->Result<String,String>{
    if selection::protected(&EditorHitIndex::parse(text).map_err(|e|e.to_string())?,path){return Err("请先解锁图层".into())}
    if path.starts_with("$.fragments"){return Err("共享片段定义被多个实例引用，请在 JSONC 中编辑".into());}
    if !matches!(direction,"up"|"down"|"top"|"bottom"){return Err("不支持的层级调整方向".into());}
    let initial=EditorHitIndex::parse(text).map_err(|e|e.to_string())?;
    let siblings=sibling_nodes(&initial.report().config.nodes,path).ok_or("元素父级不存在")?;
    let start=siblings.iter().position(|node|node.source_path==path).ok_or("元素已不存在")?;
    let target=match direction{
        "up"=>(start+1).min(siblings.len()-1),
        "down"=>start.saturating_sub(1),
        "top"=>siblings.len()-1,
        "bottom"=>0,
        _=>unreachable!(),
    };
    let mut out=text.to_owned();
    let mut position=start;
    while position!=target{
        let index=EditorHitIndex::parse(&out).map_err(|e|e.to_string())?;
        let siblings=sibling_nodes(&index.report().config.nodes,path).ok_or("元素父级不存在")?;
        let neighbor=if target<position{position-1}else{position+1};
        let first=index.span(&siblings[position].source_path).ok_or("元素范围缺失")?;
        let second=index.span(&siblings[neighbor].source_path).ok_or("目标元素范围缺失")?;
        let first_text=out.get(first.start.byte..first.end.byte).ok_or("元素范围无效")?.to_owned();
        let second_text=out.get(second.start.byte..second.end.byte).ok_or("目标元素范围无效")?.to_owned();
        let mut edits=vec![
            (first.start.byte..first.end.byte,second_text),
            (second.start.byte..second.end.byte,first_text),
        ];
        out=replace_ranges(&out,&mut edits);
        let checked=EditorHitIndex::parse(&out).map_err(|e|e.to_string())?;
        if let Some(d)=checked.report().diagnostics.first(){return Err(d.to_string());}
        position=neighbor;
    }
    Ok(out)
}

fn collect_graph_ids(nodes:&[Node],out:&mut std::collections::BTreeSet<String>){for node in nodes{out.insert(node.id.clone());let children=match &node.kind{NodeKind::Group{children}|NodeKind::Fragment{children,..}=>children,_=>continue};collect_graph_ids(children,out);}}

fn last_significant_byte(inner:&str)->Option<u8>{
    let bytes=inner.as_bytes();let mut index=0;let mut last=None;
    while index<bytes.len(){
        match bytes[index]{
            b'/' if matches!(bytes.get(index+1),Some(b'/'|b'*'))=>{index=skip_ws_and_comments(bytes,index);}
            b'"'=>{let mut in_string=true;index+=1;while index<bytes.len(){match bytes[index]{b'\\'=>index=(index+2).min(bytes.len()),b'"'=>{in_string=false;index+=1;break;},_=>index+=1,}}if !in_string{last=Some(b'"');}}
            b if b.is_ascii_whitespace()=>{index+=1;}
            b=>{last=Some(b);index+=1;}
        }
    }
    last
}

fn add_graph_node(text:&str,kind:&str)->Result<String,String>{
    if let Some(style)=kind.strip_prefix("gauge-") {
        let bars=style=="bars";
        let value=serde_json::json!({"type":"progress","id":"gauge","gauge":style,
            "width":if bars{200}else{380},"height":if bars{32}else{380},
            "ticks":if bars{24}else{64},"thickness":if bars{26}else{12},
            "value":56,"color":"#5CE5BB","background":"#354152"});
        return insert_graph_node(text,kind,value);
    }
    let value=match kind{"text"=>serde_json::json!({"id":"new-text","type":"text","x":40,"y":40,"text":"新文字","size":20,"color":"#FFFFFF"}),"rect"=>serde_json::json!({"id":"new-rect","type":"rect","x":40,"y":40,"width":80,"height":48,"color":"#73DAFF"}),"progress"=>serde_json::json!({"id":"new-progress","type":"progress","x":40,"y":40,"width":100,"height":8,"value":50,"color":"#73DAFF"}),"line"=>serde_json::json!({"id":"new-line","type":"line","x":40,"y":40,"x2":100,"y2":0,"color":"#FFFFFF"}),"arrow"=>serde_json::json!({"id":"new-arrow","type":"arrow","x":40,"y":40,"direction":"right","width":40,"height":24,"color":"#FFFFFF"}),"icon"=>serde_json::json!({"id":"new-icon","type":"icon","x":40,"y":40,"name":"cpu","size":24,"color":"#FFFFFF"}),"image"=>serde_json::json!({"id":"new-image","type":"image","x":40,"y":40,"path":"assets/image.png","width":64,"height":64,"fit":"contain"}),"video"=>serde_json::json!({"id":"new-video","type":"video","x":40,"y":40,"path":"assets/video.mp4","width":64,"height":64,"fit":"contain"}),"polygon"=>serde_json::json!({"id":"new-polygon","type":"polygon","x":40,"y":40,"points":[[0,0],[48,0],[24,40]],"color":"#FFFFFF"}),_=>return Err("不支持的节点类型".into())};
    insert_graph_node(text, kind, value)
}

fn insert_graph_node(text: &str, kind: &str, value: serde_json::Value) -> Result<String, String> {
    let parsed=EditorHitIndex::parse(text).map_err(|e|e.to_string())?;let nodes=&parsed.report().config.nodes;let base=value["id"].as_str().ok_or("默认 ID 缺失")?.to_owned();let mut ids=std::collections::BTreeSet::new();collect_graph_ids(nodes,&mut ids);for definition in parsed.report().config.fragments.values(){collect_graph_ids(definition,&mut ids);}let mut id=base.clone();let mut suffix=2;while ids.contains(&id){id=format!("{base}-{suffix}");suffix+=1;}let mut value=value;value["id"]=serde_json::json!(id);
    let (cx,cy)=parsed.report().config.mask.map_or((240.0,240.0),|m|(m.x,m.y));
    let (fw,fh)=match kind{"gauge-bars"=>(200.0,32.0),s if s.starts_with("gauge-")=>(380.0,380.0),"text"=>(96.0,24.0),"rect"=>(80.0,48.0),"progress"=>(100.0,8.0),"line"=>(100.0,0.0),"arrow"=>(40.0,24.0),"icon"=>(24.0,24.0),"image"|"video"=>(64.0,64.0),"polygon"=>(48.0,40.0),_=>(0.0,0.0)};
    let bottom=kind=="text";
    if bottom{value["anchor"]=serde_json::json!("bottom");}
    let nx=(cx-fw/2.0).round();
    let ny=(if bottom{cy+fh/2.0}else{cy-fh/2.0}).round();
    value["x"]=serde_json::json!(nx);value["y"]=serde_json::json!(ny);
    let encoded=serde_json::to_string(&value).map_err(|e|e.to_string())?;
    let nodes_span=parsed.span("$.nodes").ok_or("nodes 数组源范围缺失")?;let array_start=nodes_span.start.byte;let array_end=nodes_span.end.byte;if text.as_bytes().get(array_start)!=Some(&b'['){return Err("nodes 数组起始缺失".into());}let array=text.get(array_start..array_end).ok_or("nodes 数组源范围无效")?;let close=array.rfind(']').ok_or("nodes 数组源范围无效")?;let inner=&array[1..close];let has_nodes=!nodes.is_empty();let prefix=array[..close].trim_end();let separator=if has_nodes&&last_significant_byte(inner)!=Some(b','){","}else{""};let newline=if prefix.ends_with('\n'){""}else{"\n"};let updated=format!("{}{}{}{}\n{}",prefix,separator,newline,encoded,&array[close..]);let mut out=text.to_owned();out.replace_range(array_start..array_end,&updated);let checked=EditorHitIndex::parse(&out).map_err(|e|e.to_string())?;if let Some(d)=checked.report().diagnostics.first(){return Err(d.to_string());}Ok(out)}

/// Resize the addressed node by the pointer delta, keeping every other byte.
fn resize_node_in_text(
    text: &str,
    path: &str,
    kind: &str,
    anchor: [f64; 2],
    dx: f64,
    dy: f64,
) -> Result<String, String> {
    if !dx.is_finite() || !dy.is_finite() {
        return Err("缩放增量必须是有限数字".into());
    }
    let index = EditorHitIndex::parse(text).map_err(|d| d.to_string())?;
    let fields = node_size_fields(&index, text, path, kind)
        .ok_or_else(|| "该元素没有可调整的尺寸字段".to_string())?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut box_size = [0.0f64; 2];
    match fields.kind {
        "single" => {
            let next = fields.size_value + (dx + dy) / 2.0;
            if !next.is_finite() || next <= 0.0 || next > MAX_DIMENSION {
                return Err("目标尺寸超出允许范围".into());
            }
            box_size = [next, next];
            edits.push((fields.size.expect("size range"), format_coordinate(next)));
        }
        "uniform" => {
            let scale_x = (fields.width_value + dx) / fields.width_value;
            let scale_y = (fields.height_value + dy) / fields.height_value;
            let scale = (scale_x + scale_y) / 2.0;
            let next_w = fields.width_value * scale;
            let next_h = fields.height_value * scale;
            if !(next_w.is_finite() && next_h.is_finite()) || next_w <= 0.0 || next_h <= 0.0
                || next_w > MAX_DIMENSION || next_h > MAX_DIMENSION
            {
                return Err("目标尺寸超出允许范围".into());
            }
            box_size = [next_w, next_h];
            edits.push((fields.width.expect("width range"), format_coordinate(next_w)));
            edits.push((fields.height.expect("height range"), format_coordinate(next_h)));
        }
        _ => {
            let next_w = fields.width_value + dx;
            let next_h = fields.height_value + dy;
            if !(next_w.is_finite() && next_h.is_finite()) || next_w <= 0.0 || next_h <= 0.0
                || next_w > MAX_DIMENSION || next_h > MAX_DIMENSION
            {
                return Err("目标尺寸超出允许范围".into());
            }
            if fields.radius_value > (next_w.min(next_h)) / 2.0 + 1.0e-6 {
                return Err("圆角大于短边的一半，不能再缩小".into());
            }
            box_size = [next_w, next_h];
            edits.push((fields.width.expect("width range"), format_coordinate(next_w)));
            edits.push((fields.height.expect("height range"), format_coordinate(next_h)));
        }
    }
    let _ = anchor;
    Ok(replace_ranges(text, &mut edits))
}

fn root() -> PathBuf {
    project_root::resource_root()
}

fn remember_layout(file: &FileState) -> Option<String> {
    file.remember_recent(&root()).err().map(|e| format!("无法记录最近布局：{e}"))
}

fn current_applied(root: &Path) -> Result<Option<AppliedScene>, String> {
    match load_applied_scene(root) {
        Ok(scene) => Ok(Some(scene)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法读取 {}: {error}", applied_scene_path(root).display())),
    }
}

fn utf16_range(text: &str, span: SourceSpan) -> Range {
    Range {
        start: text[..span.start.byte].encode_utf16().count(),
        end: text[..span.end.byte].encode_utf16().count(),
    }
}

fn diag(d: &config::Diagnostic, text: &str, index: Option<&EditorHitIndex>) -> Diagnostic {
    Diagnostic {
        severity: "error",
        message: d.to_string(),
        range: index
            .and_then(|i| i.span(&d.path))
            .map(|s| utf16_range(text, s)),
    }
}

fn video_paths(nodes: &[Node], framing: video::Framing, out: &mut Vec<(PathBuf,video::Framing)>) {
    for node in nodes {
        match &node.kind {
            NodeKind::Video { path, .. } => out.push((path.clone(),framing)),
            NodeKind::Group { children } | NodeKind::Fragment { children, .. } => video_paths(children, framing, out),
            _ => {}
        }
    }
}

fn image_paths(nodes: &[Node], out: &mut Vec<PathBuf>) {
    for node in nodes {
        match &node.kind {
            NodeKind::Image { path, .. } => out.push(path.clone()),
            NodeKind::Group { children } | NodeKind::Fragment { children, .. } => {
                image_paths(children, out);
            }
            _ => {}
        }
    }
}

fn video_unavailable_for_draft(error: &file_state::FileError) -> bool {
    matches!(error, file_state::FileError::Io(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::Unsupported))
}

fn prepare(file: &FileState, text: &str) -> Result<PreparedDraft, Vec<Diagnostic>> {
    const MAX_IMAGE_CACHE: u64 = 64 * 1024 * 1024;
    let index = EditorHitIndex::parse(text).map_err(|d| vec![diag(&d, text, None)])?;
    let mut diagnostics: Vec<_> = index
        .report()
        .diagnostics
        .iter()
        .map(|d| diag(d, text, Some(&index)))
        .collect();
    let mut paths = Vec::new();
    image_paths(index.report().config.background_media.as_slice(), &mut paths);
    image_paths(&index.report().config.nodes, &mut paths);
    for nodes in index.report().config.fragments.values() { image_paths(nodes, &mut paths); }
    let mut unavailable = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut images = BTreeMap::new();
    let mut bytes = 0;
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        let image = file
            .preview_png(index.report(), &path)
            .map_err(|error| {
                if matches!(&error, file_state::FileError::Io(e) if e.kind()==ErrorKind::NotFound) {
                    unavailable.insert(path.clone());
                }
                error.to_string()
            })
            .and_then(|data| editor_hit::decode_hit_png(&data).map_err(|e| e.to_string()));
        let error = match image {
            Ok(image) => {
                let size = image.as_raw().len() as u64;
                if size <= MAX_IMAGE_CACHE - bytes {
                    bytes += size;
                    images.insert(path, image);
                    continue;
                }
                "图片缓存超过 64 MiB".into()
            }
            Err(error) => error,
        };
        diagnostics.push(Diagnostic {
            severity: if unavailable.contains(&path) { "warning" } else { "error" },
            message: format!("图片 {}: {error}", path.display()),
            range: None,
        });
    }
    let mut video_files = Vec::new();
    video_paths(index.report().config.background_media.as_slice(), video::Framing::Background(index.report().config.background_view), &mut video_files);
    video_paths(&index.report().config.nodes, video::Framing::Layer, &mut video_files);
    for nodes in index.report().config.fragments.values() { video_paths(nodes, video::Framing::Layer, &mut video_files); }
    let mut videos: video::FrameSources = BTreeMap::new();
    let mut total_video_bytes = 0usize;
    let mut seen_video_paths = BTreeSet::new();
    for (path, framing) in video_files.into_iter().collect::<BTreeSet<_>>() {
        let result = file.preview_mp4(index.report(), &path).and_then(|bytes| {
            if seen_video_paths.insert(path.clone()) {
                total_video_bytes = total_video_bytes.checked_add(bytes.len()).filter(|n| *n <= 32 * 1024 * 1024)
                    .ok_or(file_state::FileError::TooLarge)?;
            }
            video::VideoFrameSource::open_framed(&bytes, crate::config::ffmpeg_path, framing)
                .map_err(file_state::FileError::Io)
        });
        match result {
            Ok(source) => { videos.insert((path, framing), Arc::new(source)); }
            Err(error) => {
                let missing = video_unavailable_for_draft(&error);
                if missing { unavailable.insert(path.clone()); }
                diagnostics.push(Diagnostic { severity: if missing { "warning" } else { "error" }, message: format!("视频 {}：{}", path.display(), error), range: None });
            }
        }
    }
    let renderer = ConfigRenderer::from_editor_with_videos(index.report().config.clone(), file.path(), &images, &videos);
    // Downgrade only typed missing media or unavailable video decoder diagnostics.
    // Invalid media, path boundaries, fonts and schema errors stay strict.
    fn collect_missing(nodes: &[Node], paths: &BTreeSet<PathBuf>, fields: &mut BTreeSet<String>) {
        for node in nodes {
            match &node.kind {
                NodeKind::Image { path, .. } | NodeKind::Video { path, .. } if paths.contains(path) => {
                    fields.insert(format!("{}.path", node.source_path));
                }
                NodeKind::Group { children } | NodeKind::Fragment { children, .. } => collect_missing(children, paths, fields),
                _ => {}
            }
        }
    }
    let mut unavailable_fields = BTreeSet::new();
    collect_missing(index.report().config.background_media.as_slice(), &unavailable, &mut unavailable_fields);
    collect_missing(&index.report().config.nodes, &unavailable, &mut unavailable_fields);
    diagnostics.extend(renderer.diagnostics().iter().filter(|d| !unavailable_fields.contains(&d.path)).map(|d| diag(d, text, Some(&index))));
    if renderer.usable_node_count() == 0 && diagnostics.is_empty() {
        diagnostics.push(Diagnostic {
            severity: "error",
            message: "没有可渲染的节点".into(),
            range: None,
        });
    }
    Ok(PreparedDraft {
        index,
        images,
        videos,
        renderer,
        diagnostics,
    })
}

// Synthetic readings are local to the editor preview snapshot. Never publish to the supervisor.
fn simulated_state(load:f64)->hud::HudState{
    let p=load.clamp(0.,100.);
    let gpu=(p*0.84+12.).min(100.);
    hud::HudState {
        online:true,cpu_temp:Some(29.+p*0.68),cpu_load:Some(p),cpu_power:Some(12.+p*1.83),
        gpu_temp:Some(26.+gpu*0.65),gpu_load:Some(gpu),gpu_power:Some(gpu*3.1),
        gpu_mem_used_mb:Some(gpu*122.88),gpu_mem_total_mb:Some(12288.),
        cpu_fan_rpm:Some(480.+p*17.),gpu_fan_rpm:Some(gpu*24.),sys_fan_rpm:Some(420.+p*9.),
        pump_rpm:Some(1700.+p*12.),mb_temp:Some(26.+p*0.28),
        mem_percent:Some(25.+p*0.6),mem_used_mb:Some((25.+p*0.6)*327.68),mem_total_mb:Some(32768.),
        ..Default::default()
    }
}

#[test]
fn preview_simulation_clamps_and_links_memory(){
    let hi=simulated_state(150.);
    assert_eq!(hi.cpu_load,Some(100.));
    assert_eq!(simulated_state(-1.).cpu_load,Some(0.));
    assert!((hi.mem_used_mb.unwrap()/hi.mem_total_mb.unwrap()*100.-hi.mem_percent.unwrap()).abs()<0.001);
}

#[test]
fn dial_templates_render_for_simulation_and_missing_samples(){
    for id in ["tide","linen","orbit","grid"]{
        let src=editor_dial_template(id.into()).unwrap();
        let report=config::parse_jsonc(src).unwrap();
        assert!(report.diagnostics.is_empty());
        let renderer=ConfigRenderer::from_editor(report.config,"test",&std::collections::BTreeMap::new());
        let idle=renderer.render(&simulated_state(0.));
        let high=renderer.render(&simulated_state(100.));
        assert!(idle!=high);
        let fallback=renderer.render(&hud::HudState::default());
        assert!(fallback!=high);
    }
    assert!(editor_dial_template("missing".into()).is_err());
}

fn read_preview_telemetry(supervisor: &stream::Supervisor) -> hud::HudState {
    // Every start entry point (including the tray) updates the same supervisor.
    let mut source = telemetry::TelemetrySource::for_application(supervisor.preview_telemetry_path());
    hud::HudState::from_reading(&source.poll())
}

fn diagnostic_messages(diagnostics: Vec<Diagnostic>) -> String {
    diagnostics.into_iter().map(|d| d.message).collect::<Vec<_>>().join("\n")
}

impl OpenDocument {
    fn new(file: FileState) -> Self {
        Self {
            file,
            preview: None,
        }
    }

    fn document(&self) -> Document {
        Document {
            path: self.file.path().display().to_string(),
            text: self.file.source().to_owned(),
            saved: !self.file.is_template(),
            notice: None,
        }
    }

    fn save(&mut self, path: Option<&str>, text: &str) -> Result<Document, String> {
        if path != Some(self.file.path().to_string_lossy().as_ref()) {
            return Err("文档授权已变更，请重新打开".into());
        }
        // Recheck current resources even if this exact text already has a preview.
        let diagnostics = match prepare(&self.file, text) {
            Ok(draft) => draft.diagnostics,
            Err(diagnostics) => diagnostics,
        };
        let draft_warning = diagnostics.iter().any(|d| d.severity == "warning");
        if diagnostics.iter().any(|d| d.severity == "error") {
            return Err(diagnostics
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let committed = self
            .file
            .save_editor_draft(text)
            .map_err(|e| e.to_string())?
            .to_owned();
        if self
            .preview
            .as_ref()
            .is_some_and(|snapshot| snapshot.text != committed)
        {
            self.preview = None;
        }
        let mut doc = self.document();
        if draft_warning { doc.notice = Some("素材或解码器缺失：已保留引用，修复后才能应用。".into()); }
        Ok(doc)
    }

    fn apply(&self, path: &str, text: &str, root: &Path) -> Result<String, String> {
        if path != self.file.path().to_string_lossy().as_ref() {
            return Err("文档授权已变更，请重新打开".into());
        }
        let saved = self.file.source();
        if self.file.is_template() || text != saved.replace("\r\n", "\n").replace('\r', "\n") {
            return Err("请先保存当前配置".into());
        }
        self.file.with_saved_guard(|saved| {
            let invalid = |message: String| file_state::FileError::Io(std::io::Error::new(ErrorKind::InvalidData, message));
            let index = EditorHitIndex::parse(saved).map_err(|error| invalid(error.to_string()))?;
            if !index.report().diagnostics.is_empty() {
                return Err(invalid(index.report().diagnostics[0].to_string()));
            }
            let mut paths = Vec::new();
            image_paths(index.report().config.background_media.as_slice(), &mut paths);
            image_paths(&index.report().config.nodes, &mut paths);
            for nodes in index.report().config.fragments.values() { image_paths(nodes, &mut paths); }
            let mut videos_in_config = Vec::new();
            video_paths(index.report().config.background_media.as_slice(), video::Framing::Background(index.report().config.background_view), &mut videos_in_config);
            video_paths(&index.report().config.nodes, video::Framing::Layer, &mut videos_in_config);
            for nodes in index.report().config.fragments.values() { video_paths(nodes, video::Framing::Layer, &mut videos_in_config); }
            let mut video_resources: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let mut video_sources = video::FrameSources::new();
            let mut video_total = 0usize;
            for (path, framing) in videos_in_config.into_iter().collect::<BTreeSet<_>>() {
                let key = path.to_str().ok_or_else(|| invalid("MP4 path must be UTF-8".into()))?.replace('\\', "/");
                let bytes = match video_resources.entry(key) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let bytes = self.file.preview_mp4(index.report(), &path)?;
                        video_total = video_total.checked_add(bytes.len()).filter(|n| *n <= applied_scene::MAX_VIDEO_BYTES)
                            .ok_or_else(|| invalid("scene MP4 resources exceed 8 MiB".into()))?;
                        entry.insert(bytes)
                    }
                };
                let source = video::VideoFrameSource::open_framed(bytes, config::ffmpeg_path, framing)
                    .map_err(|e| invalid(e.to_string()))?;
                video_sources.insert((path, framing), Arc::new(source));
            }
            let mut resources: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let mut decoded: BTreeMap<PathBuf, RgbaImage> = BTreeMap::new();
            let mut total = 0usize;
            let mut total_decoded = 0usize;
            for path in paths {
                if decoded.contains_key(&path) { continue; }
                let key = path.to_str().ok_or_else(|| invalid("图片路径不是 UTF-8".into()))?.replace('\\', "/");
                let bytes = match resources.get(&key) {
                    Some(bytes) => bytes.clone(),
                    None => {
                        let bytes = self.file.preview_png(index.report(), &path)?;
                        total = total.checked_add(bytes.len()).filter(|n| *n <= MAX_IMAGE_BYTES)
                            .ok_or_else(|| invalid("场景 PNG 资源超过 64 MiB".into()))?;
                        resources.insert(key, bytes.clone());
                        bytes
                    }
                };
                let image = editor_hit::decode_hit_png(&bytes).map_err(|error| invalid(error.to_string()))?;
                total_decoded = total_decoded.checked_add(image.as_raw().len()).filter(|n| *n <= MAX_IMAGE_BYTES)
                    .ok_or_else(|| invalid("场景 PNG 解码资源超过 64 MiB".into()))?;
                decoded.insert(path, image);
            }
            let renderer = ConfigRenderer::from_editor_with_videos(index.report().config.clone(), self.file.path(), &decoded, &video_sources);
            if let Some(error) = renderer.diagnostics().first() { return Err(invalid(error.to_string())); }
            if renderer.usable_node_count() == 0 { return Err(invalid("没有可渲染的节点".into())); }
            let scene = AppliedScene::new_with_media(saved.to_owned(), resources, video_resources).map_err(file_state::FileError::Io)?;
            let expected = match load_applied_scene(root) {
                Ok(scene) => Some(scene),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(file_state::FileError::Io(error)),
            };
            save_applied_scene(root, expected.as_ref(), &scene).map_err(file_state::FileError::Io)?;
            Ok(format!("{:016x}", scene.revision()))
        }).map_err(|error| error.to_string())
    }

    fn render_preview(
        &mut self,
        text: String,
        read_telemetry: impl FnOnce() -> hud::HudState,
    ) -> Result<Preview, String> {
        // A failed or empty preview also supersedes the last hit snapshot.
        self.preview = None;
        let PreparedDraft {
            index,
            images,
            videos,
            renderer,
            diagnostics,
        } = match prepare(&self.file, &text) {
            Ok(draft) => draft,
            Err(diagnostics) => {
                return Ok(Preview {
                    png_base64: None,
                    diagnostics,
                    has_video: false,
                });
            }
        };
        if renderer.usable_node_count() == 0 {
            return Ok(Preview {
                png_base64: None,
                diagnostics,
                has_video: false,
            });
        }
        let has_video = !videos.is_empty();
        let telemetry = read_telemetry();
        let mut png = Cursor::new(Vec::new());
        renderer
            .render_timed(&telemetry, std::time::Instant::now())
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let png_base64 = Some(STANDARD.encode(png.into_inner()));
        self.preview = Some(Arc::new(PreviewSnapshot {
            text,
            index,
            images,
            videos,
            renderer,
            telemetry: RwLock::new(telemetry),
        }));
        Ok(Preview {
            png_base64,
            diagnostics,
            has_video,
        })
    }

    fn matching_preview(&self, text: &str) -> Option<&Arc<PreviewSnapshot>> {
        self.preview
            .as_ref()
            .filter(|snapshot| snapshot.text == text)
    }

    fn render_preview_frame(&self, text: &str) -> Result<String, String> {
        let snapshot = self.matching_preview(text).ok_or("预览已过期，请刷新布局")?;
        let telemetry = snapshot.telemetry();
        let canvas = snapshot.renderer.render_timed(&telemetry, std::time::Instant::now());
        for video in snapshot.videos.values() {
            if let Some(error) = video.error() { return Err(error); }
        }
        let mut png = Cursor::new(Vec::new());
        canvas.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        Ok(STANDARD.encode(png.into_inner()))
    }


    fn refresh_preview_telemetry(&self, text: &str, telemetry: hud::HudState) -> Result<Option<String>, String> {
        let Some(snapshot) = self.matching_preview(text) else { return Ok(None); };
        // Keep the existing compiled scene, resource validation and video playback position.
        // Only replace the in-memory telemetry. The ordinary video timer paints the next frame.
        let unchanged = snapshot.telemetry.read().map_err(|_| "preview reading state unavailable")?
            .same_render_inputs(&telemetry);
        if unchanged {
            return Ok(None);
        }
        let png = if snapshot.videos.is_empty() {
            let mut png = Cursor::new(Vec::new());
            snapshot.renderer.render_timed(&telemetry, std::time::Instant::now())
                .write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
            Some(STANDARD.encode(png.into_inner()))
        } else { None };
        *snapshot.telemetry.write().map_err(|_| "预览读数状态不可用")? = telemetry;
        Ok(png)
    }

    #[cfg(test)]
    fn hit_test(&self, text: &str, x: i32, y: i32) -> Option<HitResult> {
        self.matching_preview(text)?.hit_test(x, y)
    }
}

impl PreviewSnapshot {
    fn telemetry(&self) -> hud::HudState {
        self.telemetry.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<HitResult> {
        self.hit_layer(x, y, 0)
    }

    fn hit_layer(&self, x: i32, y: i32, depth: usize) -> Option<HitResult> {
        let telemetry = self.telemetry();
        let rendered = self.index.rendered_with_videos(&telemetry, &self.images, &self.videos);
        match rendered.hit_layout_layer(x, y, depth) {
            Hit::Node(hit) => self.hit_result(&rendered, hit),
            _ => None,
        }
    }

    fn hit_selected_path(&self, path: &str, route: &[String]) -> Option<HitResult> {
        let route: Vec<_> = route.iter().map(String::as_str).collect();
        let telemetry = self.telemetry();
        let rendered = self.index.rendered_with_videos(&telemetry, &self.images, &self.videos);
        let hit = rendered.hit_layout_path(path, &route)?;
        self.hit_result(&rendered, hit)
    }

    fn hit_result(&self, rendered: &RenderedHits<'_, '_>, hit: NodeHit<'_>) -> Option<HitResult> {
        let path = hit.node.source_path.clone();
        let resizable_path = node_xy_spans(&self.index, &path, &self.text).is_some()
            && hit.ancestors.iter().all(|ancestor| {
                find_node(&self.index.report().config.nodes, ancestor.source_path)
                    .is_some_and(|node| matches!(node.kind, NodeKind::Group { .. }))
            });
        // Text is outlined by its painted ink so the selection matches what the
        // user sees; other elements keep their declared layout box.
        let painted = rendered.coverage(&hit)?;
        let layout = rendered.layout_bounds(hit.node, hit.origin)?;
        let bounds = if matches!(hit.node.kind, NodeKind::Text { .. }) {
            painted.bounds
        } else {
            layout
        };
        let runs = painted.runs;
        let anchor = match &hit.node.kind {
            NodeKind::Text { anchor: config::TextAnchor::Bottom, .. } => "bottom",
            NodeKind::Text { .. } => "top",
            _ => "",
        };
        let point = runs.first().map_or([bounds.x, bounds.y], |run| {
            [run.x_start + (run.x_end - run.x_start - 1) / 2, run.y]
        });
        let coverage = editor_hit::NodeCoverage { bounds, runs };
        let resizable = resizable_path
            && node_geometry(hit.node, coverage.bounds).is_some_and(|geometry| geometry.exact)
            && node_size_fields(&self.index, &self.text, &path, node_kind_name(&hit.node.kind)).is_some();
        Some(HitResult {
            range: utf16_range(&self.text, hit.span),
            label: path.clone(),
            node_path: path,
            route: hit.ancestors.iter().map(|ancestor| ancestor.source_path.to_string()).collect(),
            origin: hit.origin,
            resizable,
            kind: node_kind_name(&hit.node.kind).to_string(),
            anchor: anchor.to_string(),
            coverage,
            point,
        })
    }
}


/// The box a node occupies, in native canvas coordinates, taken from its own
/// declared geometry rather than the clipped hit coverage.
struct NodeGeometry {
    box_: [f64; 4],
    /// False when part of the box had to be estimated from rendered coverage.
    exact: bool,
}

fn pixel_bounds_of(box_: [f64; 4]) -> editor_hit::PixelBounds {
    editor_hit::PixelBounds {
        x: box_[0].max(0.0).round() as u32,
        y: box_[1].max(0.0).round() as u32,
        width: box_[2].max(1.0).round() as u32,
        height: box_[3].max(1.0).round() as u32,
    }
}

fn node_geometry(node: &Node, fallback: editor_hit::PixelBounds) -> Option<NodeGeometry> {
    let x = f64::from(node.x);
    let y = f64::from(node.y);
    let (w, h, exact) = match &node.kind {
        NodeKind::Rect { width, height, .. }
        | NodeKind::Image { width, height, .. }
        | NodeKind::Video { width, height, .. }
        | NodeKind::Progress { width, height, .. }
        | NodeKind::Arrow { width, height, .. } => {
            (f64::from(*width), f64::from(*height), true)
        }
        NodeKind::Icon { size, .. } => (f64::from(*size), f64::from(*size), true),
        NodeKind::Text { .. } => (
            f64::from(fallback.width),
            f64::from(fallback.height),
            true,
        ),
        NodeKind::Line { x2, y2, width, .. } => (
            f64::from(*x2).abs().max(f64::from(*width)),
            f64::from(*y2).abs().max(f64::from(*width)),
            true,
        ),
        NodeKind::Polygon { points, .. } => {
            let mut max_x: f64 = 0.0;
            let mut max_y: f64 = 0.0;
            for point in points {
                max_x = max_x.max(f64::from(point[0]));
                max_y = max_y.max(f64::from(point[1]));
            }
            (max_x.max(1.0), max_y.max(1.0), true)
        }
        NodeKind::Group { .. } | NodeKind::Fragment { .. } => return None,
    };
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some(NodeGeometry {
        box_: [x, y, w, h],
        exact,
    })
}

/// Apply one gesture step to the gesture's own text, then enforce the panel bounds.
fn apply_gesture(session: &DragSession, dx: f64, dy: f64) -> Result<String, String> {
    let target_x = f64::from(session.origin[0]) + dx;
    let target_y = f64::from(session.origin[1]) + dy;
    if session.mode == "instance-move" {
        let text = move_node_in_text(&session.text, &session.node_path, target_x, target_y)?;
        let candidate = [
            session.start_box[0] + dx,
            session.start_box[1] + dy,
            session.start_box[2],
            session.start_box[3],
        ];
        if !box_inside_panel(candidate, session.circle) {
            return Err("移动后的实例会超出圆屏安全区".into());
        }
        return Ok(text);
    }
    if session.mode == "resize" {
        let text = resize_node_in_text(
            &session.text,
            &session.node_path,
            &session.kind,
            [session.start_box[0], session.start_box[1]],
            dx,
            dy,
        )?;
        let scaled_w = session.start_box[2] + dx;
        let scaled_h = session.start_box[3] + dy;
        // A uniform kind scales both sides; the exact numbers come from the
        // rewritten text, so re-read the box from it before judging the panel.
        let candidate = box_of_text(&text, &session.node_path, session.start_box, &session.telemetry, session.parent_origin)?;
        let _ = (scaled_w, scaled_h);
        if !box_inside_panel(candidate, session.circle) {
            return Err("调整后的元素会超出圆屏安全区".into());
        }
        Ok(text)
    } else {
        let text = move_node_in_text(&session.text, &session.node_path, target_x, target_y)?;
        // Judge the geometry that would actually be written, not the float we
        // aimed at before formatting.
        let candidate = box_of_text(&text, &session.node_path, session.start_box, &session.telemetry, session.parent_origin)?;
        if !box_inside_panel(candidate, session.circle) {
            return Err("移动后的元素会超出圆屏安全区".into());
        }
        Ok(text)
    }
}

fn anchor_inside_circle(x: f64, y: f64, circle: (f64, f64, f64)) -> bool {
    let (cx, cy, r) = circle;
    let dx = x - cx;
    let dy = y - cy;
    (dx * dx + dy * dy).sqrt() <= r + 1.0e-6
}

/// Read the candidate box back from the edited text so the panel check uses the
/// values that would actually be serialised, not an assumed scale.
fn box_of_text(text: &str, path: &str, fallback: [f64; 4], state: &hud::HudState, parent: [f32; 2]) -> Result<[f64; 4], String> {
    let index = EditorHitIndex::parse(text).map_err(|d| d.to_string())?;
    let node = find_node(&index.report().config.nodes, path).ok_or("元素已失效")?;
    if matches!(&node.kind, NodeKind::Text { .. }) {
        // Judge the visible ink, not the configured text box: the box width
        // only shifts alignment and may legitimately poke past the glass.
        let [x, y, width, height] = ConfigRenderer::editor_text_bounds(
            node, [node.x + parent[0], node.y + parent[1]], state,
        ).ok_or_else(|| "无法计算文字边界".to_string())?;
        return Ok([x, y, width, height]);
    }
    let geometry = node_geometry(node, pixel_bounds_of(fallback)).ok_or("该元素没有可用几何")?;
    let [x, y, w, h] = geometry.box_;
    Ok([x + f64::from(parent[0]), y + f64::from(parent[1]), w, h])
}

#[tauri::command]
fn editor_drag_begin(
    state: State<'_, AppState>,
    drag: State<'_, DragController>,
    text: String,
    x: i32,
    y: i32,
    sx: i32,
    sy: i32,
    mode: String,
    selected: Option<String>,
    layer: Option<usize>,
) -> Result<Option<DragStart>, String> {
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    let doc = guard.active().ok_or("请先打开配置")?;
    let Some(snapshot) = doc.matching_preview(&text) else {
        return Ok(None);
    };
    let index = &snapshot.index;
    let config = &index.report().config;

    // The gesture must edit the element the user actually selected. Identity is
    // re-confirmed at the original click point, so a handle sitting on a
    // neighbour can never retarget the edit.
    if mode == "resize" && selected.is_none() {
        // A handle hit without a named selection could belong to a neighbour.
        return Ok(None);
    }
    let hit = if let Some(path) = selected.as_deref() {
        let Some(hit) = snapshot.hit_layer(sx, sy, layer.unwrap_or(0).min(128)) else {
            return Ok(None);
        };
        let b = hit.coverage.bounds;
        let in_box = x >= b.x as i32 && x < (b.x + b.width) as i32
            && y >= b.y as i32 && y < (b.y + b.height) as i32;
        if hit.node_path != path || (mode != "resize" && !in_box) {
            return Ok(None);
        }
        hit
    } else {
        let Some(hit) = snapshot.hit_test(x, y) else {
            return Ok(None);
        };
        hit
    };
    let path = hit.node_path.clone();
    let instance_ref = hit.route.iter().rev().find(|route| {
        find_node(&config.nodes, route).is_some_and(|node| matches!(node.kind, NodeKind::Fragment { .. }))
    }).cloned();
    let edit_path = instance_ref.clone().unwrap_or_else(|| path.clone());
    // Inline group children have unique source positions. A fragment definition
    // may be shared across instances, so do not edit it through one instance.
    // The parser uses last-wins member semantics; never rewrite through a
    // duplicated collection path whose source spans could be ambiguous.
    if node_object_has_duplicate(index, &text, "$", &["nodes"])
        || hit.route.iter().any(|ancestor| node_object_has_duplicate(index, &text, ancestor, &["children"])) {
        return Err("配置中有重复的元素列表，无法安全拖动".into());
    }
    let in_fragment = instance_ref.is_some();
    if (!path.starts_with("$.nodes[") && !in_fragment) || hit.route.iter().any(|ancestor| {
        !matches!(find_node(&config.nodes, ancestor).map(|n| &n.kind), Some(NodeKind::Group { .. } | NodeKind::Fragment { .. }))
    }) {
        return Err("该嵌套元素无法安全编辑".into());
    }
    if in_fragment && mode == "resize" {
        return Err("共享片段实例目前仅支持独立移动，不支持缩放".into());
    }
    let Some(node) = find_node(&config.nodes, &edit_path) else {
        return Ok(None);
    };
    let kind = node_kind_name(&node.kind).to_string();
    let anchor = match &node.kind {
        NodeKind::Text { anchor, .. } => format!("{anchor:?}").to_lowercase(),
        _ => String::new(),
    };
    let geometry = if in_fragment {
        Some(NodeGeometry {
            box_: [
                f64::from(hit.coverage.bounds.x),
                f64::from(hit.coverage.bounds.y),
                f64::from(hit.coverage.bounds.width),
                f64::from(hit.coverage.bounds.height),
            ],
            exact: true,
        })
    } else if matches!(&node.kind, NodeKind::Text { .. }) {
        ConfigRenderer::editor_text_layout_bounds(node, hit.origin, &snapshot.telemetry())
            .map(|box_| NodeGeometry {
                box_,
                exact: true,
            })
    } else {
        node_geometry(node, hit.coverage.bounds)
    };
    let Some(geometry) = geometry else {
        return Ok(Some(DragStart {
            token: 0,
            node_path: path,
            origin: hit.origin,
            bounds: hit.coverage.bounds,
            route: hit.route.clone(),
            kind: kind.clone(),
            anchor: anchor.clone(),
            movable: false,
            resizable: false,
            resize_kind: String::new(),
            reason: "该元素没有可用的几何信息，无法安全编辑".to_string(),
        }));
    };
    let circle = gesture_circle(config);
    let target_path = &edit_path;
    let has_xy = node_xy_spans(index, target_path, &text).is_some();
    let movable = has_xy && geometry.exact;
    let resizable = !in_fragment && geometry.exact
        && node_size_fields(index, &text, target_path, &kind).is_some();
    let wants_resize = mode == "resize";
    let accepted = if wants_resize { resizable } else { movable };
    let reason = if !geometry.exact {
        "该元素的真实尺寸无法确定（例如文字未声明 width），不能安全判断圆屏边界".to_string()
    } else if wants_resize && !resizable {
        "该元素没有可调整的尺寸字段".to_string()
    } else if !wants_resize && !movable {
        "元素坐标存在歧义，无法安全拖动".to_string()
    } else {
        String::new()
    };
    let start_box = geometry.box_;
    let bounds = hit.coverage.bounds;
    let origin = if in_fragment {
        [node.x, node.y]
    } else { [node.x, node.y] };
    let mut drag_state = drag.0.lock().map_err(|e| e.to_string())?;
    drag_state.next_token += 1;
    let token = drag_state.next_token;
    drag_state.session = accepted.then(|| {
        (
            token,
            DragSession {
                path: doc.document().path,
                current: text.clone(),
                text,
                node_path: target_path.clone(),
                origin,
                mode: if wants_resize { "resize" } else if in_fragment { "instance-move" } else { "move" },
                kind: kind.clone(),
                circle,
                start_box,
                telemetry: snapshot.telemetry(),
                parent_origin: [hit.origin[0] - origin[0], hit.origin[1] - origin[1]],
                movable,
                resizable,
            },
        )
    });
    Ok(Some(DragStart {
        token,
        node_path: path,
        origin,
        bounds,
        route: hit.route.clone(),
        kind: kind.clone(),
        anchor,
        movable,
        resizable,
        resize_kind: if resizable {
            match kind.as_str() {
                "rect" | "progress" => "independent",
                "text" | "icon" => "single",
                _ => "uniform",
            }
            .to_string()
        } else {
            String::new()
        },
        reason,
    }))
}

#[tauri::command]
fn editor_drag_to(
    state: State<'_, AppState>,
    drag: State<'_, DragController>,
    token: u64,
    dx: f64,
    dy: f64,
) -> Result<String, String> {
    if !dx.is_finite() || !dy.is_finite() {
        return Err("拖动增量必须是有限数字".into());
    }
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    let doc = guard.active().ok_or("请先打开配置")?;
    let path = doc.document().path;
    let mut drag_state = drag.0.lock().map_err(|e| e.to_string())?;
    let Some((current, session)) = drag_state.session.as_ref() else {
        return Err("拖动已结束".into());
    };
    if *current != token {
        return Err("拖动会话已失效".into());
    }
    if session.path != path {
        drag_state.session = None;
        return Err("文档已切换，拖动已结束".into());
    }
    // The drag is only valid while the document still holds the preview the
    // gesture started from; a reopen or an outside edit invalidates it.
    // The gesture owns the preview only while it still shows this gesture's
    // latest text; an outside edit invalidates it.
    if doc.matching_preview(&session.current).is_none() {
        drag_state.session = None;
        return Err("预览已变化，拖动已结束".into());
    }
    let text = apply_gesture(session, dx, dy)?;
    if let Some((_, session)) = drag_state.session.as_mut() {
        session.current = text.clone();
    }
    Ok(text)
}


#[tauri::command]
fn editor_drag_frame(
    state: State<'_, AppState>,
    drag: State<'_, DragController>,
    stream: State<'_, StreamControl>,
    token: u64,
    dx: f64,
    dy: f64,
) -> Result<Option<DragFrame>, String> {
    if !dx.is_finite() || !dy.is_finite() {
        return Err("拖动增量必须是有限数字".into());
    }
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    let doc = guard.active().ok_or("请先打开配置")?;
    let path = doc.document().path;
    let drag_state = drag.0.lock().map_err(|e| e.to_string())?;
    let Some((current, session)) = drag_state.session.as_ref() else {
        return Ok(None);
    };
    if *current != token || session.path != path {
        return Ok(None);
    }
    let text = match apply_gesture(session, dx, dy) {
        Ok(text) => text,
        Err(_) => return Ok(None),
    };
    // Render from this gesture's own text; the document preview and hit
    // snapshot are untouched.
    let prepared = match prepare(&doc.file, &text) {
        Ok(prepared) => prepared,
        Err(_) => return Ok(None),
    };
    // The outline must describe the same ink the temporary frame shows. Text
    // ink is not linear in its configured box, so measure the rewritten text
    // with the same helper the resize safety check uses.
    let bounds = if session.mode == "resize" {
        box_of_text(&text, &session.node_path, session.start_box, &session.telemetry, session.parent_origin)
            .ok()
            .filter(|b| b.iter().all(|v| v.is_finite()))
    } else {
        None
    };
    let canvas = prepared.renderer.render(&read_preview_telemetry(&stream.0));
    let mut buffer = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(canvas)
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(Some(DragFrame { png_base64: STANDARD.encode(buffer.into_inner()), bounds }))
}

#[tauri::command]
fn editor_drag_commit(
    state: State<'_, AppState>,
    drag: State<'_, DragController>,
    token: u64,
    dx: f64,
    dy: f64,
) -> Result<String, String> {
    if !dx.is_finite() || !dy.is_finite() {
        return Err("拖动增量必须是有限数字".into());
    }
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    let doc = guard.active().ok_or("请先打开配置")?;
    let path = doc.document().path;
    let mut drag_state = drag.0.lock().map_err(|e| e.to_string())?;
    let Some((current, session)) = drag_state.session.as_ref() else {
        return Err("拖动已结束".into());
    };
    if *current != token || session.path != path {
        drag_state.session = None;
        return Err("拖动会话已失效".into());
    }
    let text = apply_gesture(session, dx, dy)?;
    drag_state.session = None;
    Ok(text)
}

#[tauri::command]
fn editor_drag_end(drag: State<'_, DragController>, token: u64) -> Result<(), String> {
    let mut state = drag.0.lock().map_err(|e| e.to_string())?;
    if matches!(&state.session, Some((current, _)) if *current == token) {
        state.session = None;
    }
    Ok(())
}

#[tauri::command]
fn editor_open(state: State<'_, AppState>) -> Result<Option<Document>, String> {
    let Some(path) = rfd::FileDialog::new()
        .add_filter("HUD JSONC", &["jsonc"])
        .pick_file()
    else {
        return Ok(None);
    };
    let file = FileState::open_selected(&path).map_err(|e| e.to_string())?;
    let notice = remember_layout(&file);
    let mut document = state.0.lock().map_err(|e| e.to_string())?.open(file);
    document.notice = notice;
    Ok(Some(document))
}

#[tauri::command]
async fn editor_choose_graph_media(
    state: State<'_, AppState>,
    path: String,
    text: String,
    node_path: String,
) -> Result<Option<String>, String> {
    use file_state::ImportMedia;
    let index = EditorHitIndex::parse(&text).map_err(|e| e.to_string())?;
    let node = find_node(&index.report().config.nodes, &node_path).ok_or("素材元素已不存在")?;
    let kind = match node.kind {
        NodeKind::Image { .. } => ImportMedia::Png,
        NodeKind::Video { .. } => ImportMedia::Mp4,
        _ => return Err("该元素不支持选取素材".into()),
    };
    pick_layout_media(&state, &path, Some(kind)).await.map(|pick| pick.map(|(_, relative)| relative))
}

#[tauri::command]
async fn editor_choose_background_media(state:State<'_,AppState>,path:String,text:String)->Result<Option<String>,String> {
    // Fail invalid JSONC before asking for a native media selection.
    let _ = write_background_media(&text,None)?;
    let Some((kind,relative))=pick_layout_media(&state,&path,None).await? else {return Ok(None);};
    let value=serde_json::json!({"type": if kind==file_state::ImportMedia::Png {"image"}else{"video"},"path":relative});
    write_background_media(&text,Some(&value)).map(Some)
}

async fn pick_layout_media(
    state: &State<'_,AppState>, path: &str, expected: Option<file_state::ImportMedia>,
) -> Result<Option<(file_state::ImportMedia,String)>,String> {
    use file_state::ImportMedia;
    let initial = {
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        let active = guard.active().ok_or("请先打开布局")?;
        if active.document().path != path { return Err("图形编辑文档已切换".into()); }
        active.file.media_picker_directory().to_owned()
    };
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let title = if expected.is_none() { "选择全屏背景（复制到本布局的 hud-imports 目录）" }
            else { "选择素材（复制到本布局的 hud-imports 目录）" };
        let mut dialog=rfd::FileDialog::new().set_title(title);
        dialog=match expected {
            Some(ImportMedia::Png)=>dialog.add_filter("PNG 图片",&["png"]),
            Some(ImportMedia::Mp4)=>dialog.add_filter("MP4 视频",&["mp4"]),
            None=>dialog.add_filter("背景素材（PNG 或 MP4）",&["png","mp4"]),
        };
        if initial.is_dir() { dialog=dialog.set_directory(&initial); }
        dialog.pick_file()
    }).await.map_err(|e|e.to_string())?;
    let Some(picked)=picked else {return Ok(None);};
    let kind=match expected {
        Some(kind)=>kind,
        None=>match picked.extension().and_then(|v|v.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("png")=>ImportMedia::Png,
            Some("mp4")=>ImportMedia::Mp4,
            _=>return Err("请选择本地 PNG 图片或 MP4 视频".into()),
        },
    };
    let mut guard=state.0.lock().map_err(|e|e.to_string())?;
    let active=guard.active_mut()?;
    if active.document().path!=path {return Err("图形编辑文档已切换，未导入素材".into());}
    let relative=active.file.import_picked_media(&picked,kind).map_err(|e|e.to_string())?;
    Ok(Some((kind,relative)))
}

#[tauri::command]
fn editor_open_personal(state: State<'_, AppState>) -> Result<Document, String> {
    let file = FileState::open_personal(&root()).map_err(|e| e.to_string())?;
    Ok(state.0.lock().map_err(|e| e.to_string())?.open(file))
}

#[tauri::command]
fn editor_restore_session(state: State<'_, AppState>) -> Result<Document, String> {
    let root = root();
    let (recent, notice) = match FileState::reopen_recent(&root) {
        Ok(Some(file)) => (Some(file), "已恢复上次打开的布局".to_string()),
        Ok(None) => (None, "已打开初始布局".to_string()),
        Err(e) => (None, format!("未恢复上次布局：{e} · 已回到初始布局")),
    };
    let file = match recent {
        Some(file) => file,
        None => FileState::open_personal(&root)
            .and_then(|file| { FileState::validate(file.source())?; Ok(file) })
            .or_else(|_| FileState::open_template_copy(&root)).map_err(|e| e.to_string())?,
    };
    let mut document = state.0.lock().map_err(|e| e.to_string())?.open(file);
    document.notice = Some(notice);
    Ok(document)
}

/// Open an editable built-in template draft. It must be saved to a new file.
#[tauri::command]
fn editor_default_layout(state: State<'_, AppState>) -> Result<Document, String> {
    let file = FileState::open_template_copy(&root()).map_err(|e| e.to_string())?;
    Ok(state.0.lock().map_err(|e| e.to_string())?.open(file))
}

#[tauri::command]
fn editor_save(
    state: State<'_, AppState>,
    path: Option<String>,
    text: String,
) -> Result<Option<Document>, String> {
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    let active = guard.active().ok_or("请先打开配置")?;
    if path.as_deref() != Some(active.document().path.as_str()) {
        return Err("文档授权已变更，请重新打开".into());
    }
    if active.file.requires_save_as() {
        let Some(target) = rfd::FileDialog::new()
            .add_filter("HUD JSONC", &["jsonc"])
            .set_file_name("layout.jsonc")
            .save_file() else { return Ok(None); };
        let file = FileState::new_save_target(&target).map_err(|e| e.to_string())?;
        active.file.copy_picked_media_for_save_as(&file, &text).map_err(|e| e.to_string())?;
        let mut new_document = OpenDocument::new(file);
        let target = new_document.document().path;
        let saved = new_document.save(Some(&target), &text)?;
        let recent = remember_layout(&new_document.file);
        let mut document = guard.open(new_document.file);
        document.notice = saved.notice.or(recent);
        Ok(Some(document))
    } else {
        let active = guard.active_mut()?;
        let mut document = active.save(path.as_deref(), &text)?;
        let recent = remember_layout(&active.file);
        document.notice = document.notice.or(recent);
        Ok(Some(document))
    }
}

#[tauri::command]
fn editor_select_scene(state: State<'_, AppState>, path: String) -> Result<Document, String> {
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    let mut document = guard.select(&path)?;
    document.notice = guard.active().and_then(|active| remember_layout(&active.file));
    Ok(document)
}

#[tauri::command]
fn editor_applied_scene_status() -> Result<Option<String>, String> {
    current_applied(&root()).map(|scene| scene.map(|s| format!("{:016x}", s.revision())))
}

#[tauri::command]
fn editor_apply_scene(state: State<'_, AppState>, path: String, text: String) -> Result<String, String> {
    state.0.lock().map_err(|e| e.to_string())?.active()
        .ok_or("请先打开配置")?.apply(&path, &text, &root())
}

#[tauri::command]
fn editor_dial_art()->[String;4]{
    [
        STANDARD.encode(include_bytes!("../../editor-ui/dials/tide.png")),
        STANDARD.encode(include_bytes!("../../editor-ui/dials/linen.png")),
        STANDARD.encode(include_bytes!("../../editor-ui/dials/orbit.png")),
        STANDARD.encode(include_bytes!("../../editor-ui/dials/grid.png")),
    ]
}

#[tauri::command]
fn editor_dial_template(id:String)->Result<&'static str,String>{
    match id.as_str(){
        "tide"=>Ok(include_str!("../../assets/templates/tide.jsonc")),
        "linen"=>Ok(include_str!("../../assets/templates/linen.jsonc")),
        "orbit"=>Ok(include_str!("../../assets/templates/orbit.jsonc")),
        "grid"=>Ok(include_str!("../../assets/templates/grid.jsonc")),
        _=>Err("未知仪表盘模板".into())
    }
}

#[tauri::command]
fn editor_preview_frame(state: State<'_, AppState>, path: String, text: String) -> Result<String, String> {
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.active != path { return Err("预览配置已切换".into()); }
    guard.active().ok_or("请先打开配置")?.render_preview_frame(&text)
}

#[tauri::command]
async fn editor_preview_live(app: AppHandle, path: String, text: String, simulation: Option<f64>) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        if guard.active != path { return Ok(None); }
        let stream = app.state::<StreamControl>();
        let telemetry = simulation.map(simulated_state).unwrap_or_else(||read_preview_telemetry(&stream.0));
        guard.active().ok_or("请先打开配置")?.refresh_preview_telemetry(&text, telemetry)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn editor_preview(
    state: State<'_, AppState>,
    stream: State<'_, StreamControl>,
    path: String,
    text: String,
    simulation: Option<f64>,
) -> Result<Preview, String> {
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.active != path {
        return Err("预览配置已切换".into());
    }
    guard.active_mut()?.render_preview(text, || simulation.map(simulated_state).unwrap_or_else(||read_preview_telemetry(&stream.0)))
}

#[tauri::command]
fn editor_graph_model(text:String)->Result<GraphModel,String>{
    let index=EditorHitIndex::parse(&text).map_err(|e|e.to_string())?;
    let mut nodes=Vec::new();let mut ancestors=Vec::new();
    graph_entries(&index.report().config.nodes,0,&mut ancestors,&mut nodes);
    let diagnostics=index.report().diagnostics.iter().map(|d|d.to_string()).collect();
    let background_media=index.report().config.background_media.as_ref().and_then(background_media_info).map(|mut media| {
        media["view"] = serde_json::json!(index.report().config.background_view);
        media
    });
    Ok(GraphModel{nodes,diagnostics,background_media})
}

#[tauri::command]
fn editor_graph_background_view(state: State<'_, AppState>, path: String, text: String,
                                view: config::BackgroundView) -> Result<String,String> {
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.active != path { return Err("图形编辑文档已切换".into()); }
    write_background_view(&text, view)
}

fn background_source_bytes(file: &FileState, text: &str) -> Result<(bool, Vec<u8>, config::Color), String> {
    let report = config::parse_jsonc(text).map_err(|e| e.to_string())?;
    if let Some(error) = report.diagnostics.first() { return Err(error.to_string()); }
    let media = report.config.background_media.as_ref().ok_or("请先设置全屏背景")?;
    let (video, bytes) = match &media.kind {
        NodeKind::Image {path,..} => (false, file.preview_png(&report, path)),
        NodeKind::Video {path,..} => (true, file.preview_mp4(&report, path)),
        _ => return Err("背景素材不支持预览".into()),
    };
    Ok((video, bytes.map_err(|e| e.to_string())?, report.config.background))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BackgroundThumbnail { png_base64: String, color: [u8;4] }

fn background_thumbnail(video: bool, bytes: Vec<u8>, color: config::Color) -> Result<BackgroundThumbnail,String> {
    let frame = if video {
        let source = video::VideoFrameSource::open_framed(&bytes, config::ffmpeg_path, video::Framing::SourcePreview)
            .map_err(|e| e.to_string())?;
        source.frame().ok_or("没有可用的视频帧")?
    } else {
        let png = editor_hit::decode_hit_png(&bytes).map_err(|e| e.to_string())?;
        let scaled = resize_background_thumbnail(png);
        Arc::new(scaled)
    };
    let mut data = Cursor::new(Vec::new());
    frame.write_to(&mut data, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(BackgroundThumbnail { png_base64: STANDARD.encode(data.into_inner()), color: color.0 })
}

fn resize_background_thumbnail(png: RgbaImage) -> RgbaImage {
    if png.width() <= 480 && png.height() <= 480 { png } else {
        image::DynamicImage::ImageRgba8(png).thumbnail(480,480).into_rgba8()
    }
}

#[tauri::command]
async fn editor_background_thumbnail(app: AppHandle, path: String, text: String) -> Result<BackgroundThumbnail,String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (video, bytes, color) = {
            let guard = state.0.lock().map_err(|e| e.to_string())?;
            if guard.active != path { return Err("预览文档已切换".into()); }
            let doc = guard.active().ok_or("请先打开布局")?;
            background_source_bytes(&doc.file, &text)?
        };
        background_thumbnail(video, bytes, color)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn editor_graph_background(state:State<'_,AppState>,path:String,text:String,node_path:Option<String>)->Result<String,String> {
    let guard=state.0.lock().map_err(|e|e.to_string())?;
    let doc=guard.active().ok_or("请先打开布局")?;
    if doc.document().path!=path { return Err("图形编辑文档已切换".into()); }
    match node_path {
        Some(path) => promote_background_media(&text,&path),
        None => write_background_media(&text,None),
    }
}

mod selection;

#[tauri::command]
async fn editor_graph_selection(state: State<'_, AppState>, path: String, text: String,
    paths: Vec<String>, operation: String, name: String, dx: i32, dy: i32) -> Result<String, String> {
    {
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        if guard.active().ok_or("请先打开配置")?.document().path != path {
            return Err("图形编辑文档已切换".into());
        }
    }
    tauri::async_runtime::spawn_blocking(move || selection::edit(&text, &paths, &operation, &name, dx, dy)).await.map_err(|e|e.to_string())?
}

#[tauri::command]
fn editor_graph_update(state:State<'_,AppState>,path:String,text:String,node_path:String,key:String,value:Option<serde_json::Value>)->Result<String,String>{let guard=state.0.lock().map_err(|e|e.to_string())?;let doc=guard.active().ok_or("请先打开配置")?;if doc.document().path!=path{return Err("图形编辑文档已切换".into());}update_graph_property(&text,&node_path,&key,value.as_ref())}

#[tauri::command]
fn editor_graph_add(state:State<'_,AppState>,path:String,text:String,kind:String)->Result<String,String>{let guard=state.0.lock().map_err(|e|e.to_string())?;let doc=guard.active().ok_or("请先打开配置")?;if doc.document().path!=path{return Err("图形编辑文档已切换".into());}add_graph_node(&text,&kind)}

#[tauri::command]
fn editor_graph_delete(state:State<'_,AppState>,path:String,text:String,node_path:String)->Result<String,String>{let guard=state.0.lock().map_err(|e|e.to_string())?;let doc=guard.active().ok_or("请先打开配置")?;if doc.document().path!=path{return Err("图形编辑文档已切换".into());}remove_graph_node(&text,&node_path)}

#[tauri::command]
fn editor_graph_reorder(state:State<'_,AppState>,path:String,text:String,node_path:String,direction:String)->Result<String,String>{let guard=state.0.lock().map_err(|e|e.to_string())?;let doc=guard.active().ok_or("请先打开配置")?;if doc.document().path!=path{return Err("图形编辑文档已切换".into());}reorder_graph_node(&text,&node_path,&direction)}

/// One layout pass per valid preview. No read of external assets or device state.
#[tauri::command]
async fn editor_snap_boxes(app: AppHandle, text: String)
    -> Result<std::collections::BTreeMap<String,editor_hit::PixelBounds>,String> {
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = {
            let state = app.state::<AppState>();
            let guard = state.0.lock().map_err(|e| e.to_string())?;
            guard.active().and_then(|doc|doc.matching_preview(&text)).cloned()
        };
        let mut boxes = std::collections::BTreeMap::new();
        if let Some(snap) = snapshot {
            let telemetry = snap.telemetry();
            let hit = snap.index.rendered_with_videos(&telemetry,&snap.images,&snap.videos);
            let mut pending = vec![(snap.index.report().config.nodes.as_slice(), [0.0,0.0])];
            while let Some((nodes,base)) = pending.pop(){
                for n in nodes.iter().filter(|n|!n.hidden) {
                    let origin = [base[0]+n.x,base[1]+n.y];
                    match &n.kind {
                        NodeKind::Group{children} => pending.push((children,origin)),
                        NodeKind::Fragment{..} => continue,
                        _ => if let Some(b) = hit.layout_bounds(n,origin){
                            boxes.insert(n.source_path.clone(),b);
                        }
                    }
                }
            }
        }
        Ok(boxes)
    }).await.map_err(|e|e.to_string())?
}

#[tauri::command]
async fn editor_hit_test(
    app: AppHandle,
    text: String,
    x: i32,
    y: i32,
    layer: Option<usize>,
    node_path: Option<String>,
    route: Option<Vec<String>>,
) -> Result<Option<HitResult>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let snapshot = {
            let guard = state.0.lock().map_err(|e| e.to_string())?;
            let doc = guard.active().ok_or("请先打开配置")?;
            doc.matching_preview(&text).cloned()
        };
        let Some(snapshot) = snapshot else {
            return Ok(None);
        };
        let result = match node_path.as_deref() {
            Some(path) => snapshot.hit_selected_path(path, route.as_deref().unwrap_or(&[])),
            None => snapshot.hit_layer(x, y, layer.unwrap_or(0).min(128)),
        };
        // Reject results from a preview replaced while coverage was computing.
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        let current = guard.active().and_then(|doc| doc.preview.as_ref());
        Ok(result.filter(|_| current.is_some_and(|latest| Arc::ptr_eq(latest, &snapshot))))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    const RECT: &str = r##"{"version":1,"nodes":[{"id":"rect","type":"rect","x":0,"y":0,"width":20,"height":20,"color":"#ffffff"}]}"##;
    const PROGRESS: &str = r##"{"version":1,"nodes":[{"id":"progress","type":"progress","data":"cpu.load","x":70,"y":1,"width":12,"height":4,"color":"#ffffff"}]}"##;
    const GROUP_TEXT: &str = r##"{"version":1,"mask":"none","nodes":[{"id":"g","type":"group","x":150,"y":80,"children":[{"id":"label","type":"text","x":30,"y":160,"text":"A中 HELLO","font":"metric","size":28,"anchor":"bottom","color":"#ffffff"}]}]}"##;
    const IMAGE: &str = r##"{"version":1,"nodes":[{"id":"image","type":"image","path":"asset.png","x":0,"y":0,"width":20,"height":20}]}"##;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "valkyrie-editor-tests-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn open(&self) -> OpenDocument {
            let path = self.0.join("layout.jsonc");
            fs::write(&path, RECT).unwrap();
            OpenDocument::new(FileState::open_selected(&path).unwrap())
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preview_does_not_write_an_applied_scene() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        let state_path = applied_scene_path(&dir.0);
        assert!(doc.render_preview(RECT.into(), hud::HudState::default).unwrap().png_base64.is_some());
        assert!(!state_path.exists());
        doc.apply(&doc.document().path, RECT, &dir.0).unwrap();
        let before = fs::read(&state_path).unwrap();
        doc.render_preview(PROGRESS.into(), hud::HudState::default).unwrap();
        assert_eq!(fs::read(&state_path).unwrap(), before);
    }

    #[cfg(feature = "sensor-review")]
    #[test]
    fn refreshing_live_readings_keeps_compiled_scene_hit_geometry_and_draft_identity() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        let initial = doc.render_preview(PROGRESS.into(), hud::HudState::default).unwrap().png_base64.unwrap();
        let snapshot = doc.matching_preview(PROGRESS).unwrap().clone();
        assert!(doc.refresh_preview_telemetry(RECT, hud::HudState::default()).unwrap().is_none());
        let next = doc.refresh_preview_telemetry(PROGRESS, hud::HudState {
            cpu_load: Some(75.0), ..Default::default()
        }).unwrap().unwrap();
        assert_ne!(initial, next);
        assert!(Arc::ptr_eq(&snapshot, doc.matching_preview(PROGRESS).unwrap()));
        assert_eq!(snapshot.telemetry().cpu_load, Some(75.0));
        assert!(doc.hit_test(PROGRESS, 72, 2).is_some());
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(), RECT);
        assert!(!applied_scene_path(&dir.0).exists());
    }

    #[test]
    fn switching_documents_releases_old_preview_without_forgetting_the_document() {
        let dir = TestDir::new();
        let paths = [dir.0.join("a.jsonc"), dir.0.join("b.jsonc")];
        for path in &paths { fs::write(path, RECT).unwrap(); }
        let mut docs = Documents::default();
        let a = docs.open(FileState::open_selected(&paths[0]).unwrap());
        let doc = docs.active_mut().unwrap();
        doc.render_preview(RECT.into(), hud::HudState::default).unwrap();
        let old = Arc::downgrade(doc.preview.as_ref().unwrap());
        let b = docs.open(FileState::open_selected(&paths[1]).unwrap());
        assert!(old.upgrade().is_none());
        assert_eq!(docs.select(&a.path).unwrap().text, a.text);
        assert_eq!(docs.select(&b.path).unwrap().text, b.text);
    }

    #[test]
    fn saving_valid_drafts_never_writes_the_applied_snapshot() {
        let dir = TestDir::new();
        let mut a = dir.open();
        let path_a = a.document().path;
        let snapshot = applied_scene_path(&dir.0);

        let source_a = PROGRESS;
        a.save(Some(&path_a), source_a).unwrap();
        assert!(!snapshot.exists());
        let before = a.apply(&path_a, source_a, &dir.0).unwrap();
        let bytes_before = fs::read(&snapshot).unwrap();

        a.save(Some(&path_a), RECT).unwrap();
        let path_b = dir.0.join("another layout.jsonc");
        fs::write(&path_b, PROGRESS).unwrap();
        let mut b = OpenDocument::new(FileState::open_selected(&path_b).unwrap());
        let saved_b = b.save(Some(&b.document().path), RECT).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), bytes_before);
        assert!(FileState::new_save_target(&snapshot).is_err());
        assert!(FileState::open_selected(&snapshot).is_err());

        let after = b.apply(&saved_b.path, RECT, &dir.0).unwrap();
        assert_ne!(before, after);
        assert_eq!(load_applied_scene(&dir.0).unwrap().jsonc(), RECT);
    }

    #[test]
    fn s5_recent_b_does_not_replace_applied_a() {
        let dir = TestDir::new();
        let a = dir.open();
        a.apply(&a.document().path, RECT, &dir.0).unwrap();
        let snapshot = applied_scene_path(&dir.0);
        let before = fs::read(&snapshot).unwrap();
        let path = dir.0.join("another layout.jsonc");
        fs::write(&path, PROGRESS).unwrap();
        let b = FileState::open_selected(&path).unwrap();
        b.remember_recent(&dir.0).unwrap();
        let file = FileState::reopen_recent(&dir.0).unwrap().unwrap();
        assert_eq!(file.path(), path.canonicalize().unwrap());
        let mut restored = OpenDocument::new(file);
        assert_eq!(restored.document().text, PROGRESS);
        assert!(restored.render_preview(PROGRESS.into(), hud::HudState::default).unwrap().png_base64.is_some());
        assert_eq!(fs::read(&snapshot).unwrap(), before);
        fs::remove_file(path).unwrap();
        assert!(FileState::reopen_recent(&dir.0).is_err());
    }

    #[test]
    fn malformed_video_is_strict_and_never_replaces_last_good_snapshot() {
        // Use a fresh process so this test cannot change another test's decoder setting.
        if std::env::var_os("VALKYRIE_TEST_NO_DECODER_CHILD").is_none() {
            let dir=TestDir::new();
            let result=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","tests::malformed_video_is_strict_and_never_replaces_last_good_snapshot"])
                .env("VALKYRIE_TEST_NO_DECODER_CHILD","1")
                .env("VALKYRIE_FFMPEG",dir.0.join("not-installed.exe")).output().unwrap();
            assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stdout));
            return;
        }
        let dir=TestDir::new();
        let mut doc=dir.open();
        let path=doc.document().path;
        doc.apply(&path,RECT,&dir.0).unwrap();
        let snapshot=applied_scene_path(&dir.0);
        let previous=fs::read(&snapshot).unwrap();
        fs::write(dir.0.join("clip.mp4"),b"0000ftypisom").unwrap();
        let video=IMAGE.replace("asset.png","clip.mp4").replace("\"type\":\"image\"","\"type\":\"video\"");
        assert!(config::ffmpeg_path().is_err());
        assert!(doc.save(Some(&path),&video).is_err());
        assert!(doc.apply(&path,&video,&dir.0).is_err());
        assert_eq!(fs::read(&snapshot).unwrap(),previous);
    }

    #[test]
    fn video_drafts_admit_missing_decoder_but_not_invalid_content() {
        let media_err = |kind| file_state::FileError::Io(std::io::Error::from(kind));
        assert!(video_unavailable_for_draft(&media_err(ErrorKind::NotFound)));
        assert!(video_unavailable_for_draft(&media_err(ErrorKind::Unsupported)));
        assert!(!video_unavailable_for_draft(&media_err(ErrorKind::InvalidData)));
        assert!(!video_unavailable_for_draft(&file_state::FileError::TooLarge));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a synthetic local over-4096 pixel-wide MP4 and an unset/invalid external FFmpeg"]
    fn playable_container_without_available_decoder_saves_draft_but_not_applied_scene() {
        let fixture = PathBuf::from(std::env::var_os("VALKYRIE_TEST_OVERSIZE_MP4").expect("test fixture"));
        assert!(config::ffmpeg_path().is_err(), "the optional FFmpeg must be unavailable in this test process");
        let dir = TestDir::new();
        let mut doc = dir.open();
        let path = doc.document().path;
        doc.apply(&path, RECT, &dir.0).unwrap();
        let snapshot = applied_scene_path(&dir.0);
        let before = fs::read(&snapshot).unwrap();
        fs::copy(fixture, dir.0.join("clip.mp4")).unwrap();
        let text = IMAGE.replace("asset.png", "clip.mp4").replace("\"type\":\"image\"", "\"type\":\"video\"");
        let draft = doc.save(Some(&path), &text).expect("valid layout can be saved if only a decoder is unavailable");
        assert!(draft.notice.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(doc.apply(&path, &text, &dir.0).is_err());
        assert_eq!(fs::read(&snapshot).unwrap(), before);
    }

    #[test]
    fn missing_assets_save_as_draft_without_replacing_last_applied_snapshot() {
        let dir=TestDir::new();
        let mut doc=dir.open();
        let path=doc.document().path;
        let revision=doc.apply(&path, RECT, &dir.0).unwrap();
        let snapshot=applied_scene_path(&dir.0);
        let old=fs::read(&snapshot).unwrap();
        assert_eq!(revision,format!("{:016x}",load_applied_scene(&dir.0).unwrap().revision()));
        let mp4=IMAGE.replace("asset.png","media/missing.mp4").replace("\"type\":\"image\"","\"type\":\"video\"");
        for text in [IMAGE,mp4.as_str()] {
            let saved=doc.save(Some(&path),text).unwrap();
            assert!(saved.notice.unwrap().contains("修复后才能应用"));
            assert_eq!(fs::read_to_string(&path).unwrap(),text);
            assert!(doc.apply(&path,text,&dir.0).is_err());
            assert_eq!(fs::read(&snapshot).unwrap(),old);
        }
        let unsafe_text=IMAGE.replace("asset.png","../outside.png");
        assert!(doc.save(Some(&path),&unsafe_text).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(),mp4);
    }

    #[test]
    fn bad_candidate_does_not_overwrite_applied_scene() {
        let dir = TestDir::new();
        let doc = dir.open();
        doc.apply(&doc.document().path, RECT, &dir.0).unwrap();
        let state_path = applied_scene_path(&dir.0);
        let before = fs::read(&state_path).unwrap();
        assert!(doc.apply(&doc.document().path, PROGRESS, &dir.0).is_err());
        let bad_path = dir.0.join("bad.jsonc");
        fs::write(&bad_path, IMAGE).unwrap();
        let candidate = OpenDocument::new(FileState::open_selected(&bad_path).unwrap());
        assert!(candidate.apply(&candidate.document().path, IMAGE, &dir.0).is_err());
        assert_eq!(fs::read(&state_path).unwrap(), before);
    }

    #[test]
    fn apply_refuses_externally_changed_saved_document() {
        let dir = TestDir::new();
        let doc = dir.open();
        let path = doc.document().path;
        doc.apply(&path, RECT, &dir.0).unwrap();
        let snapshot = fs::read(applied_scene_path(&dir.0)).unwrap();
        fs::write(doc.file.path(), PROGRESS).unwrap();
        assert!(doc.apply(&path, RECT, &dir.0).is_err());
        assert_eq!(fs::read(applied_scene_path(&dir.0)).unwrap(), snapshot);
    }

    #[test]
    fn template_hit_returns_serializable_coverage() {
        let dir = TestDir::new();
        let file = FileState::open_personal(&dir.0).unwrap();
        let text = file.source().to_owned();
        let mut doc = OpenDocument::new(file);
        assert!(
            doc.render_preview(text.clone(), hud::HudState::default)
                .unwrap()
                .png_base64
                .is_some()
        );
        for (x, y) in [(120, 365), (180, 105), (0, 0)] {
            let start = std::time::Instant::now();
            let response = serde_json::to_string(&doc.hit_test(&text, x, y)).unwrap();
            eprintln!(
                "hit ({x}, {y}): {:?}, {} JSON bytes",
                start.elapsed(),
                response.len()
            );
            let response: serde_json::Value = serde_json::from_str(&response).unwrap();
            if !response.is_null() {
                assert!(response["bounds"]["width"].as_u64().unwrap() > 0);
                assert!(response["runs"][0]["xEnd"].is_u64());
            }
        }
    }

    #[test]
    fn grouped_mixed_text_keeps_a_resizable_path_through_two_size_changes() {
        let dir = TestDir::new();
        let path = dir.0.join("group-text.jsonc");
        fs::write(&path, GROUP_TEXT).unwrap();
        let file = FileState::open_selected(&path).unwrap();
        let mut doc = OpenDocument::new(file);
        let route = vec!["$.nodes[0]".to_owned()];
        let leaf = "$.nodes[0].children[0]";

        assert!(doc.render_preview(GROUP_TEXT.into(), hud::HudState::default).unwrap().png_base64.is_some());
        let first_hit = doc.matching_preview(GROUP_TEXT).unwrap().hit_selected_path(leaf, &route).unwrap();
        assert!(first_hit.resizable, "group-owned text should expose the resize handle");
        assert_eq!(first_hit.kind, "text");
        assert_eq!(first_hit.coverage.bounds.y + first_hit.coverage.bounds.height, 240);
        let first_bounds = first_hit.coverage.bounds;

        let first_text = resize_node_in_text(GROUP_TEXT, leaf, "text", [180.0, 200.0], 8.0, 8.0).unwrap();
        assert!(first_text.contains("\"size\":36"), "{first_text}");
        assert!(doc.render_preview(first_text.clone(), hud::HudState::default).unwrap().png_base64.is_some());
        let second_hit = doc.matching_preview(&first_text).unwrap().hit_selected_path(leaf, &route).unwrap();
        assert!(second_hit.resizable, "the first resize must preserve the next handle");
        assert!(second_hit.coverage.bounds.height >= first_bounds.height);
        assert_eq!(second_hit.coverage.bounds.y + second_hit.coverage.bounds.height, 240);

        let second_text = resize_node_in_text(&first_text, leaf, "text", [180.0, 200.0], 8.0, 8.0).unwrap();
        assert!(second_text.contains("\"size\":44"), "{second_text}");
        assert!(doc.render_preview(second_text.clone(), hud::HudState::default).unwrap().png_base64.is_some());
        let third_hit = doc.matching_preview(&second_text).unwrap().hit_selected_path(leaf, &route).unwrap();
        assert!(third_hit.resizable, "the second resize must still expose the handle");
        assert!(third_hit.coverage.bounds.height >= second_hit.coverage.bounds.height);
        assert_eq!(third_hit.coverage.bounds.y + third_hit.coverage.bounds.height, 240);
    }

    #[test]
    fn hit_uses_only_latest_rendered_draft_and_telemetry() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        assert!(doc.hit_test(PROGRESS, 72, 2).is_none());
        let preview = doc
            .render_preview(PROGRESS.into(), || hud::HudState {
                cpu_load: Some(50.0),
                ..Default::default()
            })
            .unwrap();
        assert!(preview.png_base64.is_some());
        assert!(preview.diagnostics.is_empty());
        let hit = doc.hit_test(PROGRESS, 72, 2).unwrap();
        assert_eq!(hit.coverage.bounds, editor_hit::PixelBounds { x: 70, y: 1, width: 12, height: 4 });
        let painted = |x| hit.coverage.runs.iter().any(|r| r.y == 2 && (r.x_start..r.x_end).contains(&x));
        assert!(painted(72) && painted(75));
        assert!(!painted(76) && !painted(80));
        // The empty half of the bar still belongs to the manipulation box.
        assert!(doc.hit_test(PROGRESS, 80, 2).is_some());
        assert!(doc.hit_test(PROGRESS, 81, 4).is_some());
        assert!(doc.hit_test(PROGRESS, 82, 2).is_none());
        assert!(doc.hit_test(PROGRESS, 72, 5).is_none());
        assert!(doc.hit_test(&format!("{PROGRESS} "), 72, 2).is_none());
        doc.render_preview(PROGRESS.into(), hud::HudState::default)
            .unwrap();
        assert!(doc.hit_test(PROGRESS, 72, 2).is_none());
        doc.render_preview(RECT.into(), hud::HudState::default)
            .unwrap();
        assert!(doc.hit_test(PROGRESS, 72, 2).is_none());
        assert!(doc.hit_test(RECT, 2, 2).is_some());
        let preview = doc
            .render_preview("{".into(), hud::HudState::default)
            .unwrap();
        assert!(preview.png_base64.is_none());
        assert!(doc.hit_test(RECT, 2, 2).is_none());
    }

    #[test]
    fn background_view_preview_save_reopen_and_apply_use_original_pixels() {
        let dir=TestDir::new();
        let mut doc=dir.open();
        let path=doc.document().path;
        doc.apply(&path,RECT,&dir.0).unwrap();
        let snapshot=applied_scene_path(&dir.0);
        let baseline=fs::read(&snapshot).unwrap();
        RgbaImage::from_fn(24,8,|x,_|image::Rgba(if x<8 {[250,3,9,255]} else if x<16 {[19,194,48,255]} else {[14,21,250,255]})).save(dir.0.join("asset.png")).unwrap();
        let center=RECT.replace("\"version\":1,","\"version\":1,\"mask\":\"circle\", \"backgroundMedia\":{ /* keep inner comment */ \"type\":\"image\",\"path\":\"asset.png\" },");
        let view=config::BackgroundView {zoom:175,pan_x:-1000,pan_y:1000};
        let selected=write_background_view(&center,view).unwrap();
        assert!(selected.contains("/* keep inner comment */"));
        let (is_video,bytes,color)=background_source_bytes(&doc.file,&selected).unwrap();
        let thumb=background_thumbnail(is_video,bytes,color).unwrap();
        let pixels=image::load_from_memory(&STANDARD.decode(thumb.png_base64).unwrap()).unwrap().to_rgb8();
        assert_eq!(pixels.dimensions(),(24,8));
        assert_eq!(pixels.get_pixel(0,4).0,[250,3,9]);
        assert_eq!(pixels.get_pixel(23,4).0,[14,21,250]);
        let preview=doc.render_preview(selected.clone(),hud::HudState::default).unwrap();
        assert!(preview.diagnostics.is_empty());
        let pixels=image::load_from_memory(&STANDARD.decode(preview.png_base64.unwrap()).unwrap()).unwrap().to_rgb8();
        for pt in [(240,5),(5,240),(474,240),(240,474)] {
            assert_eq!(pixels.get_pixel(pt.0,pt.1).0,[250,3,9]);
        }
        assert_eq!(pixels.get_pixel(0,0).0,[0,0,0]);
        assert_eq!(config::parse_jsonc(&selected).unwrap().config.nodes,config::parse_jsonc(&center).unwrap().config.nodes);
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(),RECT);
        assert_eq!(fs::read(&snapshot).unwrap(),baseline);
        doc.save(Some(&path),&selected).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(),baseline);
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(),selected);
        // Reopen from disk through FileState, not via the original preview.
        let doc=OpenDocument::new(FileState::open_selected(&dir.0.join("layout.jsonc")).unwrap());
        assert_eq!(doc.document().text,selected);
        assert_eq!(doc.document().path,path);
        doc.apply(&path,&selected,&dir.0).unwrap();
        assert_eq!(load_applied_scene(&dir.0).unwrap().jsonc(),selected);
        let reset=write_background_view(&selected,Default::default()).unwrap();
        assert_eq!(config::parse_jsonc(&reset).unwrap().config.background_view,Default::default());
        assert!(write_background_view(&selected,config::BackgroundView {zoom:99,..view}).is_err());
        assert!(write_background_view(&selected,config::BackgroundView {pan_y:1001,..view}).is_err());
        assert!(config::parse_jsonc(&selected.replace("\"zoom\":175","\"zoom\":175.5")).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires synthetic wide H.264 via VALKYRIE_TEST_FRAME_H264"]
    fn background_view_video_source_is_bounded_uncropped_and_animated_after_edit() {
        let dir=TestDir::new();
        let mut doc=dir.open();
        let path=doc.document().path;
        let mp4=PathBuf::from(std::env::var_os("VALKYRIE_TEST_FRAME_H264").expect("synthetic MP4"));
        let relative=doc.file.import_picked_media(&mp4,file_state::ImportMedia::Mp4).unwrap();
        let text=write_background_media(RECT,Some(&serde_json::json!({"type":"video","path":relative}))).unwrap();
        let selected=write_background_view(&text,config::BackgroundView {zoom:180,pan_x:-1000,pan_y:1000}).unwrap();
        let (is_video,bytes,color)=background_source_bytes(&doc.file,&selected).unwrap();
        let thumb=background_thumbnail(is_video,bytes,color).unwrap();
        let frame=image::load_from_memory(&STANDARD.decode(thumb.png_base64).unwrap()).unwrap();
        assert!(frame.width()<=480 && frame.height()<=480 && frame.width()>frame.height());
        let preview=doc.render_preview(selected.clone(),hud::HudState::default).unwrap();
        assert!(preview.diagnostics.is_empty());
        assert!(preview.has_video);
        let first=preview.png_base64.unwrap();
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(4);
        loop {
            if doc.render_preview_frame(&selected).unwrap()!=first {break;}
            assert!(std::time::Instant::now()<deadline,"confirmed framing must keep animating");
            std::thread::sleep(std::time::Duration::from_millis(65));
        }
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(),RECT);
        assert!(!applied_scene_path(&dir.0).is_file());
        doc.save(Some(&path),&selected).unwrap();
        doc.apply(&path,&selected,&dir.0).unwrap();
        assert_eq!(load_applied_scene(&dir.0).unwrap().jsonc(),selected);
    }

    #[test]
    fn background_promotion_preview_save_and_apply_keep_transaction_boundaries() {
        let dir=TestDir::new();
        let mut doc=dir.open();
        let path=doc.document().path;
        doc.apply(&path,RECT,&dir.0).unwrap();
        let snapshot=applied_scene_path(&dir.0);
        let baseline=fs::read(&snapshot).unwrap();
        RgbaImage::from_pixel(12,4,image::Rgba([19,194,48,255])).save(dir.0.join("asset.png")).unwrap();
        let original=IMAGE.replace("\"version\":1,","\"version\":1,\"mask\":\"circle\",\n// Keep the other comments.\n");
        let promoted=promote_background_media(&original,"$.nodes[0]").unwrap();
        assert!(promoted.contains("// Keep the other comments."));
        let valid=config::parse_jsonc(&promoted).unwrap();
        assert!(valid.config.nodes.is_empty());
        assert_eq!(background_media_info(valid.config.background_media.as_ref().unwrap()).unwrap()["path"],"asset.png");
        let preview=doc.render_preview(promoted.clone(),hud::HudState::default).unwrap();
        let image=image::load_from_memory(&STANDARD.decode(preview.png_base64.unwrap()).unwrap()).unwrap().to_rgb8();
        assert_eq!(image.get_pixel(5,240).0,[19,194,48], "full background reaches the ring beyond the 220px mask");
        assert_eq!(image.get_pixel(0,0).0,[0,0,0]);
        assert_eq!(fs::read(&snapshot).unwrap(),baseline,"promotion and preview do not Apply");
        doc.save(Some(&path),&promoted).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(),baseline,"Save remains separate from Apply");
        doc.apply(&path,&promoted,&dir.0).unwrap();
        let applied=load_applied_scene(&dir.0).unwrap();
        assert_eq!(applied.jsonc(),promoted);
        assert!(applied.images().contains_key("asset.png"));
        let replaced=write_background_media(&promoted,Some(&serde_json::json!({"type":"video","path":"later.mp4"}))).unwrap();
        assert_eq!(decoded_object_keys(&replaced,&replaced).iter().filter(|k|*k=="backgroundMedia").count(),1);
        let clear=write_background_media(&replaced,None).unwrap();
        assert!(config::parse_jsonc(&clear).unwrap().config.background_media.is_none());
        assert!(write_background_media(&promoted,Some(&serde_json::json!({"type":"image","path":"../outside.png"}))).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn picked_png_import_automatically_targets_relative_preview_without_applying() {
        let dir = TestDir::new();
        let external = TestDir::new();
        let mut doc = dir.open();
        let path = doc.document().path;
        doc.apply(&path, RECT, &dir.0).unwrap();
        let snapshot = applied_scene_path(&dir.0);
        let old = fs::read(&snapshot).unwrap();
        let png = external.0.join("local image.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 238, 33, 255])).save(&png).unwrap();
        let relative = doc.file.import_picked_media(&png, file_state::ImportMedia::Png).unwrap();
        assert!(relative.starts_with("hud-imports/"));
        assert_eq!(fs::read(dir.0.join(&relative)).unwrap(), fs::read(&png).unwrap());
        let next = update_graph_property(IMAGE, "$.nodes[0]", "path", Some(&serde_json::json!(relative))).unwrap();
        let preview = doc.render_preview(next.clone(), hud::HudState::default).unwrap();
        assert!(preview.diagnostics.is_empty());
        let pixels = image::load_from_memory(&STANDARD.decode(preview.png_base64.unwrap()).unwrap()).unwrap().to_rgb8();
        assert_eq!(pixels.get_pixel(5, 5).0, [9, 238, 33]);
        assert!(update_graph_property(&next, "$.nodes[0]", "path", Some(&serde_json::json!(""))).is_err());
        assert_eq!(fs::read(&snapshot).unwrap(), old, "choosing and previewing never apply");
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(), RECT, "choosing and previewing never save");
        assert!(doc.file.import_picked_media(&png, file_state::ImportMedia::Mp4).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires synthetic Windows H.264 MP4 from VALKYRIE_TEST_PICK_MP4"]
    fn picked_mp4_imports_and_advances_native_preview_frames_without_applying() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        let path = doc.document().path;
        doc.apply(&path, RECT, &dir.0).unwrap();
        let snapshot = applied_scene_path(&dir.0);
        let old = fs::read(&snapshot).unwrap();
        assert!(config::ffmpeg_path().is_err(), "fixture must use native playback");
        let mp4 = PathBuf::from(std::env::var_os("VALKYRIE_TEST_PICK_MP4").expect("synthetic MP4"));
        let relative = doc.file.import_picked_media(&mp4, file_state::ImportMedia::Mp4).unwrap();
        assert!(relative.starts_with("hud-imports/"));
        assert_eq!(fs::read(dir.0.join(&relative)).unwrap(), fs::read(&mp4).unwrap());
        let video = IMAGE.replace("asset.png", "fixture.mp4").replace("\"type\":\"image\"", "\"type\":\"video\"");
        let next = update_graph_property(&video, "$.nodes[0]", "path", Some(&serde_json::json!(relative))).unwrap();
        let preview = doc.render_preview(next.clone(), hud::HudState::default).unwrap();
        assert!(preview.diagnostics.is_empty(), "{}", preview.diagnostics.len());
        assert!(preview.has_video);
        let first = preview.png_base64.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if doc.render_preview_frame(&next).unwrap() != first { break; }
            assert!(std::time::Instant::now() < deadline, "preview must advance beyond its first frame");
            std::thread::sleep(std::time::Duration::from_millis(65));
        }
        assert_eq!(fs::read(&snapshot).unwrap(), old);
        assert_eq!(fs::read_to_string(dir.0.join("layout.jsonc")).unwrap(), RECT);
    }

    #[test]
    fn hit_uses_approved_image_snapshot_and_save_checks_fresh_resources() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        let asset = dir.0.join("asset.png");
        RgbaImage::from_pixel(2, 2, image::Rgba([255, 255, 255, 255]))
            .save(&asset)
            .unwrap();
        let preview = doc
            .render_preview(IMAGE.into(), hud::HudState::default)
            .unwrap();
        assert!(preview.png_base64.is_some());
        assert!(preview.diagnostics.is_empty());
        assert!(doc.hit_test(IMAGE, 2, 2).is_some());
        fs::write(&asset, b"bad png").unwrap();
        assert!(doc.hit_test(IMAGE, 2, 2).is_some());
        let path = doc.document().path;
        assert!(doc.save(Some(&path), IMAGE).is_err());
        assert_eq!(fs::read_to_string(doc.file.path()).unwrap(), RECT);
        let preview = doc
            .render_preview(IMAGE.into(), hud::HudState::default)
            .unwrap();
        assert!(preview.png_base64.is_none());
        assert!(!preview.diagnostics.is_empty());
        assert!(doc.hit_test(IMAGE, 2, 2).is_none());
    }

    #[test]
    fn save_rejects_actual_renderer_diagnostics_and_empty_scene() {
        let dir = TestDir::new();
        let mut doc = dir.open();
        let path = doc.document().path;
        let invalid = r##"{"version":1,"nodes":[{"id":"ok","type":"rect","width":20,"height":20,"color":"#ffffff"},{"id":"bad","type":"icon","name":"not-a-real-icon","size":16}]}"##;
        assert!(FileState::validate(invalid).is_ok());
        assert!(
            doc.save(Some(&path), invalid)
                .err()
                .unwrap()
                .contains("unknown built-in icon")
        );
        assert!(
            doc.save(Some(&path), r#"{"version":1,"nodes":[]}"#)
                .is_err()
        );
        assert_eq!(fs::read_to_string(doc.file.path()).unwrap(), RECT);
    }
}

#[tauri::command]
fn editor_device_watch_state(watcher: State<'_, device_watch::Watcher>) -> Option<u32> {
    watcher.generation()
}

#[tauri::command]
async fn editor_device_preflight(watcher: State<'_, device_watch::Watcher>) -> Result<Option<preflight::Report>, String> {
    let before = watcher.generation();
    let report = tauri::async_runtime::spawn_blocking(preflight::inspect)
        .await
        .map_err(|_| "设备查询未完成".to_string())?;
    // A plug/unplug during enumeration invalidates that sample.
    Ok((before == watcher.generation()).then_some(report))
}

#[tauri::command]
fn editor_stream_start(state: State<StreamControl>, fps:Option<u8>) -> Result<stream::StreamStatus, String> {
    state.0.start_rate(fps.unwrap_or(4))?;
    Ok(state.0.status())
}

fn login_startup_enabled() -> Result<bool, String> {
    #[cfg(windows)] {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let subkey = std::env::var("VALKYRIE_RUN_KEY")
            .unwrap_or_else(|_| "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into());
        let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(subkey) {
            Ok(key) => key,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("无法读取当前用户登录启动项：{e}")),
        };
        match key.get_value::<String, _>("ValkyrieHUDClient") {
            Ok(value) => Ok(owned_startup(&value)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("无法读取 V360 HUD 启动项：{e}")),
        }
    }
    #[cfg(not(windows))] { Ok(false) }
}

fn owned_startup(value: &str) -> bool {
    value == startup_command() || value == startup_command().trim_end_matches(" --background")
}

fn startup_command() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    format!("\"{}\" --background", exe.display())
}

fn set_login_startup(enabled: bool) -> Result<(), String> {
    #[cfg(windows)] {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let subkey = std::env::var("VALKYRIE_RUN_KEY")
            .unwrap_or_else(|_| "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into());
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(subkey)
            .map_err(|e| format!("无法打开当前用户登录启动项：{e}"))?;
        let current = key.get_value::<String, _>("ValkyrieHUDClient");
        if enabled {
            let desired = startup_command();
            if current.as_ref().is_ok_and(|value| !owned_startup(value)) {
                return Err("同名启动项内容不属于 V360 HUD，拒绝覆盖".into());
            }
            if current.is_err() && key.enum_values().any(|entry| entry.is_ok_and(|(name, _)| name == "ValkyrieHUDClient")) {
                return Err("同名启动项不可读取，拒绝覆盖".into());
            }
            key.set_value("ValkyrieHUDClient", &desired)
                .map_err(|e| format!("无法写入 V360 HUD 登录启动项：{e}"))?;
        } else {
            match current {
                Ok(value) if owned_startup(&value) => key.delete_value("ValkyrieHUDClient")
                    .map_err(|e| format!("无法移除 V360 HUD 登录启动项：{e}"))?,
                Ok(_) => return Err("发现内容不匹配的同名启动项，拒绝移除".into()),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(format!("无法校验 V360 HUD 启动项：{e}")),
            }
        }
        Ok(())
    }
    #[cfg(not(windows))] { let _ = enabled; Err("Windows 登录启动仅在 Windows 上可用".into()) }
}

#[tauri::command]
fn editor_login_startup_setting() -> Result<bool, String> { login_startup_enabled() }

#[tauri::command]
fn editor_set_login_startup(enabled: bool) -> Result<(), String> { set_login_startup(enabled) }

#[tauri::command]
fn editor_auto_stream_setting() -> Result<bool, String> {
    FileState::auto_stream(&root()).map_err(|e| e.to_string())
}

#[tauri::command]
fn editor_set_auto_stream(enabled: bool) -> Result<(), String> {
    FileState::set_auto_stream(&root(), enabled).map_err(|e| e.to_string())
}

#[derive(Default)]
struct StartupStream(OnceLock<Result<(), String>>);

impl StartupStream {
    fn run_once(&self, run: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        self.0.get_or_init(run).clone()
    }
}

#[cfg(test)]
#[test]
fn host_startup_outcome_is_single_shot_across_concurrent_frontend_rebuilds() {
    let startup = StartupStream::default();
    let runs = AtomicU64::new(0);
    std::thread::scope(|scope| {
        let checks: Vec<_> = (0..8).map(|_| scope.spawn(|| {
            startup.run_once(|| {
                runs.fetch_add(1, Ordering::SeqCst);
                Err("fixture: no applied scene".into())
            })
        })).collect();
        for check in checks {
            assert_eq!(check.join().unwrap().unwrap_err(), "fixture: no applied scene");
        }
    });
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

fn start_configured_stream(app: &AppHandle) -> Result<(), String> {
    app.state::<StartupStream>().run_once(|| {
        if !editor_auto_stream_setting()? { return Ok(()); }
        if current_applied(&root())?.is_none() {
            return Err("没有已应用的场景，未自动启动推屏".into());
        }
        app.state::<StreamControl>().0.start_applied()
    })
}

/// The UI reads the one host-startup outcome; reopening the UI never starts a stream.
#[tauri::command]
async fn editor_auto_stream_outcome(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || start_configured_stream(&app))
        .await.map_err(|e| e.to_string())?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ParkedSession {
    held: editor_lifecycle::Held,
    document: Document,
    open_paths: Vec<String>,
}

#[tauri::command]
fn editor_parked_session(
    lifecycle: State<editor_lifecycle::Lifecycle>, state: State<AppState>,
) -> Result<Option<ParkedSession>, String> {
    let Some(held) = lifecycle.held() else { return Ok(None); };
    let docs = state.0.lock().map_err(|e| e.to_string())?;
    if docs.active != held.draft.path {
        return Err("暂存草稿与当前文档不匹配；未覆盖任何内容".into());
    }
    let document = docs.active().ok_or("找不到暂存草稿的原始文档")?.document();
    Ok(Some(ParkedSession { held, document, open_paths: docs.opened.keys().cloned().collect() }))
}

#[tauri::command]
fn editor_frontend_ready(
    app: AppHandle, lifecycle: State<editor_lifecycle::Lifecycle>, serial: Option<u32>,
) -> Result<(), String> {
    lifecycle.ready(&app, serial)
}

#[tauri::command]
fn editor_hide_pending_input(app: AppHandle) {
    tray::hide_preserving_input(&app);
}

#[tauri::command]
async fn editor_park_interface(
    window: tauri::WebviewWindow, draft: editor_lifecycle::Draft,
) -> Result<(), String> {
    if window.label() != editor_lifecycle::LABEL {
        return Err("只能从主编辑器关闭界面".into());
    }
    draft.validate()?;
    let lifecycle = window.state::<editor_lifecycle::Lifecycle>();
    let cached = {
        let state = window.state::<AppState>();
        let mut docs = state.0.lock().map_err(|e| e.to_string())?;
        if docs.active != draft.path {
            return Err("当前文档已经切换，未关闭编辑器".into());
        }
        let file = &docs.active().ok_or("当前没有可暂存的布局")?.file;
        let dirty = file.source() != draft.text;
        lifecycle.park(draft, dirty)?;
        docs.opened.values_mut().filter_map(|doc| doc.preview.take()).collect::<Vec<_>>()
    };
    #[cfg(windows)]
    window.state::<webview_memory::Target>().forget();
    let result = window.destroy().map_err(|e| format!("不能关闭编辑器界面：{e}"));
    if result.is_err() { lifecycle.park_failed(window.app_handle()); }
    // Video cleanup joins only the editor's preview decoder; never block the
    // UI thread or touch the separately owned screen/sampling processes.
    tauri::async_runtime::spawn_blocking(move || { drop(cached); fonts::Fonts::release_idle_cache(); });
    result
}

#[tauri::command]
fn editor_stream_stop(state: State<StreamControl>) -> Result<stream::StreamStatus, String> {
    state.0.stop()?;
    Ok(state.0.status())
}


#[derive(serde::Serialize)]
struct SensorLayoutStatus {
    draft: Option<Vec<String>>,
    applied: Option<Vec<String>>,
    applied_state: &'static str,
    revision: Option<String>,
}

#[tauri::command]
async fn editor_sensor_layout(text: String) -> Result<SensorLayoutStatus, String> {
    #[cfg(not(feature = "sensor-review"))]
    {
        let _ = text;
        Err("此档不提供传感器布局对照".into())
    }
    #[cfg(feature = "sensor-review")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let draft = config_render::layout_sensor_keys(&text);
            let (applied, applied_state, revision) = match current_applied(&root()) {
                Ok(Some(scene)) => {
                    let fields = config_render::layout_sensor_keys(scene.jsonc());
                    let state = if fields.is_some() { "valid" } else { "invalid" };
                    (fields, state, Some(format!("{:016x}", scene.revision())))
                }
                Ok(None) => (None, "absent", None),
                Err(_) => (None, "invalid", None),
            };
            SensorLayoutStatus { draft, applied, applied_state, revision }
        }).await.map_err(|e| format!("布局对照失败：{e}"))
    }
}

#[tauri::command]
async fn editor_sensor_catalog(app: AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(feature = "sensor-review")]
    return tauri::async_runtime::spawn_blocking(move || {
        match app.state::<StreamControl>().0.sensor.catalog() {
            Ok(catalog) => serde_json::json!({"phase":"fresh", "timestamp_ms":catalog.timestamp_ms, "partial":catalog.partial,
                "sensors":catalog.sensors.values().map(telemetry::catalog::Sensor::view).collect::<Vec<_>>() }),
            Err(phase) => serde_json::json!({"phase":phase, "partial":false, "sensors":[] }),
        }
    }).await.map_err(|e| format!("无法读取传感器列表：{e}"));
    #[cfg(not(feature = "sensor-review"))]
    { let _ = app; Err("此档不提供传感器列表".into()) }
}

#[tauri::command]
async fn editor_elevate_bridge(app: AppHandle) -> Result<String,String> {
    #[cfg(all(windows,feature="sensor-review"))]
    return tauri::async_runtime::spawn_blocking(move || app.state::<StreamControl>().0.sensor.elevate())
        .await.map_err(|e| e.to_string())?;
    #[cfg(not(all(windows,feature="sensor-review")))]
    { let _ = app; Err("此版本不支持单独提升采样权限".into()) }
}

#[tauri::command]
fn editor_sampling_privilege() -> Option<&'static str> {
    #[cfg(all(windows, feature = "sensor-review"))]
    return Some(match windows_user::elevated() {
        Ok(true) => "elevated",
        Ok(false) => "standard",
        Err(_) => "unknown",
    });
    #[cfg(not(all(windows, feature = "sensor-review")))]
    None
}

#[tauri::command]
async fn editor_pawnio_status() -> Result<pawnio::Status, String> {
    #[cfg(all(windows, feature = "sensor-review"))]
    return tauri::async_runtime::spawn_blocking(pawnio::inspect).await.map_err(|e| e.to_string());
    #[cfg(not(all(windows, feature = "sensor-review")))]
    Ok(pawnio::Status::Unavailable)
}

#[tauri::command]
fn editor_open_pawnio_site() -> Result<(), String> { pawnio::open_site() }

#[tauri::command]
fn editor_open_libusb_site() -> Result<(), String> {
    #[cfg(windows)]
    return desktop_support::OfficialSite::LibUsb.open();
    #[cfg(not(windows))]
    Err("仅 Windows 支持此驱动入口".into())
}

#[cfg(feature = "sensor-review")]
fn insert_sensor_node(text: &str, sensor: &telemetry::catalog::Sensor) -> Result<String, String> {
    if sensor.kind.unit().is_none() || !telemetry::catalog::valid_id(&sensor.id) {
        return Err("此读数暂不能绑定".into());
    }
    // Text layer IDs are ASCII. A display label cannot become a template or JSONC fragment.
    let label: String = sensor.name.chars().take(24).map(|c| {
        if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }
    }).collect();
    let label = label.trim_matches('-');
    let suffix = &sensor.id[..8];
    let id = if label.is_empty() { format!("sensor-{suffix}") } else { format!("sensor-{label}-{suffix}") };
    let binding = format!("lhm.{}", sensor.id);
    insert_graph_node(text, "text", serde_json::json!({"id":id,
        "type":"text","text":"","data":binding,"fallback":"N/A","size":20,"color":"#FFFFFF",
        "precision":sensor.kind.precision()}))
}

#[cfg(all(test, feature = "sensor-review"))]
#[test]
fn sensor_insertion_edits_only_jsonc_text_and_rejects_unbindable_types() {
    use telemetry::catalog::{Kind, Sensor, fixture_id};
    let original = "{\n  // preserve layout note\n  \"version\":1,\"nodes\":[]\n}";
    let mut sensor = Sensor { id: fixture_id(), kind: Kind::Voltage,
        name: "字样 {cpu_temp} \"example\"".into(), hardware: "Board".into(), value: Some(1.25) };
    let draft = insert_sensor_node(original, &sensor).unwrap();
    assert!(draft.contains("// preserve layout note"));
    let parsed = config::parse_jsonc(&draft).unwrap();
    assert!(parsed.diagnostics.is_empty());
    assert!(matches!(&parsed.config.nodes[0].kind, NodeKind::Text { data: Some(binding), text, .. }
        if binding == &format!("lhm.{}", sensor.id) && text.is_empty()));
    sensor.kind = Kind::Other;
    assert!(insert_sensor_node(original, &sensor).is_err());
}

#[tauri::command]
async fn editor_sensor_add(app: AppHandle, path: String, text: String, id: String) -> Result<String, String> {
    #[cfg(feature = "sensor-review")]
    return tauri::async_runtime::spawn_blocking(move || {
        if !telemetry::catalog::valid_id(&id) { return Err("传感器 ID 无效".into()); }
        let catalog = app.state::<StreamControl>().0.sensor.catalog()
            .map_err(|_| "没有新鲜的传感器列表；请确认采样状态并重试")?;
        let sensor = catalog.sensors.get(&id).ok_or("传感器已不在本轮列表")?;
        let state = app.state::<AppState>();
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        if guard.active().ok_or("请先打开配置")?.document().path != path {
            return Err("图形编辑文档已切换".into());
        }
        insert_sensor_node(&text, sensor)
    }).await.map_err(|e| e.to_string())?;
    #[cfg(not(feature = "sensor-review"))]
    { let _ = (app, path, text, id); Err("此档不提供传感器绑定".into()) }
}

#[tauri::command]
fn editor_sensor_start(state: State<StreamControl>) -> Result<sensor_review::Status, String> {
    state.0.sensor.start()?;
    Ok(state.0.sensor.status())
}

#[tauri::command]
fn editor_sensor_diagnostic(window: tauri::WebviewWindow, state: State<StreamControl>, open: bool) {
    if window.label() == editor_lifecycle::LABEL {
        state.0.sensor.diagnostic(open && matches!(window.is_visible(), Ok(true)));
    }
}

#[tauri::command]
fn editor_sensor_automatic(state: State<StreamControl>) -> sensor_review::Status {
    state.0.sensor.restore_automatic();
    state.0.sensor.status()
}

#[tauri::command]
async fn editor_sensor_stop(app: AppHandle) -> Result<sensor_review::Status, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let supervisor = &app.state::<StreamControl>().0;
        supervisor.sensor.stop()?;
        Ok(supervisor.sensor.status())
    }).await.map_err(|e| format!("采样停止任务失败：{e}"))?
}

#[tauri::command]
fn editor_stream_status(state: State<StreamControl>) -> stream::StreamStatus {
    state.0.status()
}

#[tauri::command]
async fn editor_quit_after_confirmation(app: AppHandle) -> Result<(), String> {
    let app_for_stop = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        tray::quit_when_stream_stops(&app_for_stop)
    })
    .await
    .map_err(|e| format!("停止推流任务失败：{e}"))?;
    result
}

#[tauri::command]
fn editor_ack_tray_quit(state: State<'_, TrayQuitState>) {
    state.inner().ack();
}

#[tauri::command]
fn editor_ffmpeg_path() -> Option<String> {
    config::ffmpeg_path().ok().map(|path| path.display().to_string())
}

#[tauri::command]
async fn editor_choose_ffmpeg() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择已解压的 bin/ffmpeg.exe")
            .add_filter("FFmpeg", &["exe"])
            .pick_file()
        else {
            return Ok(None);
        };
        if !path.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("ffmpeg.exe")) {
            return Err("请选择已解压的 bin/ffmpeg.exe".into());
        }
        let canonical = config::ffmpeg_local_absolute(&path).ok_or("请选择存在的本地 FFmpeg 程序")?;
        video::check_ffmpeg_executable(&canonical).map_err(|e| e.to_string())?;
        let root = project_root::resource_root();
        save_ffmpeg_setting(&root, &path)?;
        Ok(Some(path.display().to_string()))
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn editor_test_ffmpeg() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let path = config::ffmpeg_path()?;
        video::check_ffmpeg_executable(&path).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn editor_open_ffmpeg_site() -> Result<(), String> {
    #[cfg(windows)]
    { desktop_support::OfficialSite::FFmpeg.open() }
    #[cfg(not(windows))]
    { Err("Windows 构建下载：https://ffmpeg.org/download.html#build-windows".into()) }
}

fn editor_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn main() {
    if let Some(result) = project_root::flavour_check() {
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let package_check = std::env::args_os().skip(1).eq([std::ffi::OsStr::new("--check-package")]);
    if package_check || cfg!(feature = "portable") {
        if let Err(error) = project_root::verify_portable_package() {
            if !package_check {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("V360 HUD")
                    .set_description(format!("便携包缺少必要文件，请完整解压后再启动。\n{error}"))
                    .show();
            }
            std::process::exit(1);
        }
        if package_check {
            // Read the exact embedded production payload; do not initialize a
            // window, WebView runtime, single instance, sensors, or display.
            let context = editor_context();
            for asset in ["index.html", "app.css", "app.js", "studio.js"] {
                let key = tauri::utils::assets::AssetKey::from(asset);
                if context.assets().get(&key).is_none_or(|bytes| bytes.is_empty()) {
                    std::process::exit(1);
                }
            }
            return;
        }
    }
    #[cfg(windows)]
    {
        use desktop_support::Runtime;
        let probe_only = std::env::args_os().skip(1).eq([std::ffi::OsStr::new("--check-webview2-runtime")]);
        let status = desktop_support::webview_status();
        if probe_only {
            std::process::exit(match status { Runtime::Ready => 0, Runtime::Missing => 2, Runtime::Unknown => 3 });
        }
        if status == Runtime::Missing && !std::env::args_os().skip(1).eq([std::ffi::OsStr::new("--background")]) {
            desktop_support::offer_webview_help(true);
            return;
        }
    }
    // Only interactive editors participate, not the noninteractive checks or the CLI.
    // Keep this handle for the entire application life, including when hidden in the tray.
    #[cfg(windows)]
    let _instance = match windows_user::Instance::acquire() {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            if windows_user::activate_editor() { return; }
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Info)
                .set_title("V360 HUD 已在运行")
                .set_description("请回到已打开的窗口。如果窗口已隐藏，请从 Windows 通知区域的 V360 HUD Studio 托盘图标恢复。")
                .show();
            return;
        }
        Err(error) => {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("V360 HUD 未启动")
                .set_description(format!("无法确认当前 Windows 用户只有一个编辑器实例，未再打开窗口。请检查是否已有 V360 HUD Studio 在托盘运行。\n{error}"))
                .show();
            return;
        }
    };
    // A login launch starts a native tray host, not a hidden WebView. A manual
    // launch opens the editor, including when re-activating an existing host.
    let background = std::env::args_os().skip(1).eq([std::ffi::OsStr::new("--background")]);
    let mut context = editor_context();
    if background {
        for window in &mut context.config_mut().app.windows { window.create = false; }
    }
    let application = tauri::Builder::default()
        .manage(AppState(Mutex::new(Documents::default())))
        .manage(DragController(Mutex::new(DragState::default())))
        .manage(StreamControl(stream::Supervisor::new(
            &project_root::resource_root(),
        )))
        .manage(TrayQuitState::default())
        .manage(StartupStream::default())
        .manage(editor_lifecycle::Lifecycle::for_launch(background))
        .setup(|app| {
            app.manage(device_watch::Watcher::register());
            #[cfg(windows)]
            app.manage(webview_memory::Target::default());
            tray::install(app)?;
            #[cfg(windows)]
            {
                let handle = app.handle().clone();
                windows_user::listen_for_editor_activation(move || editor_lifecycle::request(&handle, false));
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                let _ = start_configured_stream(&handle);
            });
            #[cfg(feature = "sensor-review")]
            {
                let handle = app.handle().clone();
                // The app host, not the window, tracks bridge demand. A single
                // worker serializes reconciles even with the editor unloaded.
                std::thread::Builder::new().name("hud-sensor-demand".into()).spawn(move || loop {
                    handle.state::<StreamControl>().0.sync_sensor();
                    std::thread::sleep(std::time::Duration::from_millis(500));
                })?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            editor_open,
            editor_open_personal,
            editor_restore_session,
            editor_default_layout,
            editor_save,
            editor_select_scene,
            editor_device_preflight,
            editor_device_watch_state,
            editor_applied_scene_status,
            editor_apply_scene,
            editor_preview,
            editor_graph_model,
            editor_graph_update,
            editor_graph_selection,
            editor_graph_add,
            editor_graph_delete,
        editor_choose_graph_media,
        editor_choose_background_media,
        editor_graph_background_view,
        editor_background_thumbnail,
        editor_graph_background,
            editor_graph_reorder,
            editor_preview_frame,
            editor_preview_live,
            editor_dial_template,
            editor_dial_art,
            editor_snap_boxes,
            editor_hit_test,
            editor_stream_start,
            editor_login_startup_setting,
            editor_set_login_startup,
            editor_auto_stream_setting,
            editor_set_auto_stream,
            editor_auto_stream_outcome,
            editor_parked_session,
            editor_frontend_ready,
            editor_park_interface,
            editor_hide_pending_input,
            editor_stream_stop,
            editor_stream_status,
            editor_sensor_start,
            editor_sensor_stop,
            editor_sensor_diagnostic,
            editor_sensor_automatic,
            editor_sensor_layout,
            editor_sensor_catalog,
            editor_sensor_add,
            editor_pawnio_status,
            editor_sampling_privilege,
            editor_elevate_bridge,
            editor_open_pawnio_site,
            editor_open_libusb_site,
            editor_quit_after_confirmation,
            editor_ack_tray_quit,
            editor_ffmpeg_path,
            editor_choose_ffmpeg,
        editor_test_ffmpeg,
        editor_open_ffmpeg_site,
            editor_drag_begin,
            editor_drag_to,
            editor_drag_frame,
            editor_drag_commit,
            editor_drag_end
        ])
        .on_window_event(tray::handle_window_event)
        .build(context);
    let application = match application {
        Ok(application) => application,
        Err(error) => {
            eprintln!("editor launch failed: {error}");
            #[cfg(windows)]
            desktop_support::offer_webview_help(false);
            return;
        }
    };
    application.run(|app, event| match event {
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. }
                if label == editor_lifecycle::LABEL => {
                    app.state::<StreamControl>().0.sensor.diagnostic(false);
                    editor_lifecycle::destroyed(app);
                },
            // Tauri emits an implicit exit after the final window closes.
            // Only the tray's explicit exit may terminate this Rust host.
            tauri::RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
            _ => {}
        });
}

#[cfg(test)]
mod drag_tests {
    use super::*;

    const DOC: &str = r##"{
  // keep this comment exactly
  "version": 1,
  "nodes": [
    {"id": "a", "type": "rect", "x": 10, "y": 20, "width": 5, "height": 6, "color": "#FF0000"},
    {"id": "b", "type": "rect", "x": 30, "y": 40, "width": 7, "height": 8, "color": "#00FF00"}
  ]
}"##;

    #[test]
    fn moves_only_the_target_coordinates() {
        let moved = move_node_in_text(DOC, "$.nodes[0]", 44.0, 55.0).unwrap();
        assert!(moved.contains(r#""x": 44, "y": 55"#), "{moved}");
        assert!(moved.contains("// keep this comment exactly"));
        assert!(moved.contains(r#""x": 30, "y": 40"#), "second node untouched");
        assert_eq!(moved.len(), DOC.len(), "no characters added or removed");
    }

    #[test]
    fn rejects_nodes_without_numeric_coordinates() {
        let body = r#"{"id":"t","type":"text","x":1,"y":2,"text":"hi"}"#;
        assert!(move_node_in_text(body, "$", 3.0, 4.0).is_err());
        assert!(move_node_in_text(DOC, "$.nodes[9]", 1.0, 1.0).is_err());
    }

    #[test]
    fn same_position_is_a_no_op() {
        let moved = move_node_in_text(DOC, "$.nodes[0]", 10.0, 20.0).unwrap();
        assert_eq!(moved, DOC);
    }

    const TRICKY: &str = r##"{
  "version": 1,
  "nodes": [
    {"id": "a", /* keep */ "x": 1e2, "y": 20,
     "width": 5, "height": 6, "color": "#123456"}
  ]
}"##;

    #[test]
    fn exponents_and_comments_survive_a_move() {
        let moved = move_node_in_text(TRICKY, "$.nodes[0]", 130.0, 45.0).unwrap();
        assert!(moved.contains("/* keep */"), "{moved}");
        assert!(moved.contains(r#""x": 130, "y": 45"#), "{moved}");
        assert!(moved.contains(r##""color": "#123456""##), "later key intact: {moved}");
    }

    #[test]
    fn decimals_round_to_integers() {
        let doc = r##"{"version":1,"nodes":[{"id":"a","type":"rect","x":10.5,"y":20.5,"width":5,"height":6,"color":"#010203"}]}"##;
        let moved = move_node_in_text(doc, "$.nodes[0]", 11.0, 21.0).unwrap();
        assert!(moved.contains(r#""x":11,"y":21"#), "{moved}");
    }

    #[test]
    fn rejects_non_numeric_and_non_finite_targets() {
        let doc = r##"{"version":1,"nodes":[{"id":"a","type":"rect","x":"10","y":20,"width":5,"height":6,"color":"#010203"}]}"##;
        assert!(move_node_in_text(doc, "$.nodes[0]", 1.0, 1.0).is_err());
        assert!(move_node_in_text(doc, "$.nodes[0]", f64::NAN, 1.0).is_err());
        assert!(move_node_in_text(doc, "$.nodes[0]", 1.0, f64::INFINITY).is_err());
    }

    #[test]
    fn duplicate_members_are_rejected() {
        let dup = r##"{"version":1,"nodes":[{"id":"a","type":"rect","x":10,"x":20,"y":30,"width":5,"height":6,"color":"#010203"}]}"##;
        assert!(move_node_in_text(dup, "$.nodes[0]", 40.0, 50.0).is_err(), "ambiguous x must be refused");
        let ok = r##"{"version":1,"nodes":[{"id":"a","type":"rect","x":10,"y":30,"width":5,"height":6,"color":"#010203"}]}"##;
        assert!(move_node_in_text(ok, "$.nodes[0]", 40.0, 50.0).is_ok());
    }

    #[test]
    fn fractional_delta_keeps_the_decimal() {
        let doc = r##"{"version":1,"nodes":[{"id":"a","type":"rect","x":10.5,"y":20.25,"width":5,"height":6,"color":"#010203"}]}"##;
        let moved = move_node_in_text(doc, "$.nodes[0]", 10.75, 20.5).unwrap();
        assert!(moved.contains(r#""x":10.75,"y":20.5"#), "{moved}");
    }
}

#[cfg(test)]
mod s6_graph_tests {
    use super::*;

    const DOC: &str = r##"{
  "version": 1,
  // retain this comment
  "nodes": [
    {"id":"label","type":"text","x":10,"y":20,"text":"Hello","size":18},
    {"id":"box","type":"rect","x":40,"y":50,"width":30,"height":20,"color":"#ffffff"}
  ]
}"##;

    #[test]
    fn graph_property_edit_preserves_unrecognized_members_and_comments() {
        let parsed=EditorHitIndex::parse(DOC).unwrap();
        assert_eq!(parsed.report().diagnostics.len(),0);
        assert_eq!(parsed.report().config.nodes.iter().map(|n|n.id.as_str()).collect::<Vec<_>>(),vec!["label","box"]);
        assert_eq!(find_node(&parsed.report().config.nodes,"$.nodes[0]").map(|n|n.id.as_str()),Some("label"));
        let updated = update_graph_property(DOC, "$.nodes[0]", "text", Some(&serde_json::json!("Updated"))).unwrap();
        assert!(updated.contains("// retain this comment"));
        assert!(updated.contains("\"text\":\"Updated\""));
        assert!(config::parse_jsonc(&updated).is_ok());
    }

    #[test]
    fn graph_add_and_delete_are_valid_and_keep_neighbor_nodes() {
        let added = add_graph_node(DOC, "text").unwrap();
        let index = EditorHitIndex::parse(&added).unwrap();
        assert_eq!(index.report().config.nodes.len(), 3);
        let id = &index.report().config.nodes[2].id;
        let deleted = remove_graph_node(&added, "$.nodes[1]").unwrap();
        let result = EditorHitIndex::parse(&deleted).unwrap();
        assert_eq!(result.report().config.nodes.len(), 2);
        assert_eq!(result.report().config.nodes[0].id, "label");
        assert_eq!(result.report().config.nodes[1].id, id.as_str());
        assert!(deleted.contains("// retain this comment"));
    }

    #[test]
    fn graph_model_lists_validated_top_level_and_group_children() {
        let source = r##"{"version":1,"nodes":[{"id":"g","type":"group","children":[{"id":"child","type":"rect","width":10,"height":10,"color":"#ffffff"}]}]}"##;
        let index = EditorHitIndex::parse(source).unwrap();
        let mut entries = Vec::new();
        graph_entries(&index.report().config.nodes, 0, &mut Vec::new(), &mut entries);
        assert_eq!(entries.iter().map(|e| (e.id.as_str(),e.depth)).collect::<Vec<_>>(), vec![("g",0),("child",1)]);
        assert_eq!(entries[1].route, vec!["$.nodes[0]".to_string()]);
        assert_eq!((entries[1].index, entries[1].siblings), (0, 1));
    }

    #[test]
    fn graph_reorder_swaps_only_sibling_source_objects() {
        let source = r##"{"version":1,"nodes":[
            {"id":"a","type":"rect","width":10,"height":10,"color":"#ffffff"},
            {"id":"b","type":"rect","width":20,"height":20,"color":"#ffffff"},
            {"id":"c","type":"rect","width":30,"height":30,"color":"#ffffff"}
        ]}"##;
        let top = reorder_graph_node(source, "$.nodes[0]", "top").unwrap();
        let ids: Vec<_> = EditorHitIndex::parse(&top).unwrap().report().config.nodes.iter().map(|n| n.id.clone()).collect();
        assert_eq!(ids, ["b", "c", "a"]);
        let down = reorder_graph_node(source, "$.nodes[2]", "down").unwrap();
        let ids: Vec<_> = EditorHitIndex::parse(&down).unwrap().report().config.nodes.iter().map(|n| n.id.clone()).collect();
        assert_eq!(ids, ["a", "c", "b"]);
        assert_eq!(reorder_graph_node(source, "$.nodes[2]", "top").unwrap(), source);
    }

    #[test]
    fn visual_layer_order_matches_the_painted_overlap() {
        let source = r##"{"version":1,"nodes":[
            {"id":"green","type":"rect","width":30,"height":30,"color":"#00FF00"},
            {"id":"blue","type":"rect","width":30,"height":30,"color":"#0000FF"}
        ]}"##;
        let pixel = |text: &str| {
            let config = config::parse_jsonc(text).unwrap().config;
            let renderer = ConfigRenderer::from_editor(config, Path::new("example.jsonc"), &BTreeMap::new());
            renderer.render(&hud::HudState::default()).get_pixel(10, 10).0
        };
        assert_eq!(pixel(source), [0, 0, 255]);
        let top = reorder_graph_node(source, "$.nodes[0]", "top").unwrap();
        assert_eq!(pixel(&top), [0, 255, 0]);
        let bottom = reorder_graph_node(&top, "$.nodes[1]", "bottom").unwrap();
        assert_eq!(pixel(&bottom), [0, 0, 255]);
    }

    #[test]
    fn graph_reorder_updates_group_children_and_rejects_fragment_definitions() {
        let source = r##"{"version":1,"nodes":[{"id":"g","type":"group","children":[
            {"id":"a","type":"rect","width":10,"height":10,"color":"#ffffff"},
            {"id":"b","type":"rect","width":20,"height":20,"color":"#ffffff"}
        ]}],"fragments":{"card":[{"id":"t","type":"text","x":1,"y":2,"text":"A","size":12}]}}"##;
        let moved = reorder_graph_node(source, "$.nodes[0].children[0]", "up").unwrap();
        let children = match &EditorHitIndex::parse(&moved).unwrap().report().config.nodes[0].kind {
            NodeKind::Group { children } => children.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
            _ => panic!("group"),
        };
        assert_eq!(children, ["b", "a"]);
        assert!(reorder_graph_node(source, "$.fragments.card[0]", "up").is_err());
    }

    #[test]
    fn graph_group_child_and_group_itself_can_be_edited_and_deleted() {
        let source = r##"{"version":1,"nodes":[{"id":"g","type":"group","x":10,"y":20,"children":[
            {"id":"child","type":"rect","x":5,"y":6,"width":10,"height":10,"color":"#ffffff"}]}]}"##;
        let moved = update_graph_property(source, "$.nodes[0]", "x", Some(&serde_json::json!(30.0))).unwrap();
        assert!(moved.contains(r#""x":30"#), "{moved}");
        let child = update_graph_property(&moved, "$.nodes[0].children[0]", "y", Some(&serde_json::json!(9.0))).unwrap();
        assert!(child.contains(r#""y":9"#), "{child}");
        let deleted_child = remove_graph_node(&child, "$.nodes[0].children[0]").unwrap();
        let report = config::parse_jsonc(&deleted_child).unwrap();
        assert_eq!(report.config.nodes.len(), 1);
        assert!(matches!(&report.config.nodes[0].kind, NodeKind::Group { children } if children.is_empty()));
        assert!(remove_graph_node(&deleted_child, "$.nodes[0]").is_ok(), "empty group must be deletable");
    }

    #[test]
    fn shared_fragment_definition_cannot_be_deleted_from_graph_view() {
        let source = r##"{"version":1,"nodes":[{"id":"ref","type":"fragment","ref":"card","x":0,"y":0}],
            "fragments":{"card":[{"id":"title","type":"text","x":1,"y":2,"text":"A","size":12}]}}"##;
        let parsed = EditorHitIndex::parse(source).unwrap();
        let definition_child = parsed.report().config.nodes.iter()
            .flat_map(|node| match &node.kind {
                NodeKind::Fragment { children, .. } => children.iter().map(|child| child.id.clone()).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .next()
            .expect("expanded fragment child");
        assert!(remove_graph_node(source, "$.fragments.card[0]").is_err());
        assert_eq!(definition_child, "title");
        assert!(remove_graph_node(source, "$.nodes[0]").is_ok());
    }

    #[test]
    fn clearing_optional_graph_property_removes_member_and_stays_valid_jsonc() {
        let cleared = update_graph_property(DOC, "$.nodes[0]", "size", None).unwrap();
        assert!(!cleared.contains("\"size\""), "{cleared}");
        assert!(cleared.contains("// retain this comment"));
        let parsed = EditorHitIndex::parse(&cleared).unwrap();
        assert_eq!(parsed.report().diagnostics.len(), 0);
        assert!(config::parse_jsonc(&cleared).unwrap().config.nodes[0].id == "label");
        let without_font = update_graph_property(DOC, "$.nodes[0]", "font", None).unwrap();
        assert!(config::parse_jsonc(&without_font).is_ok(), "{without_font}");
        let again = update_graph_property(&without_font, "$.nodes[0]", "font", None).unwrap();
        assert_eq!(again, without_font);
        assert!(update_graph_property(DOC, "$.nodes[1]", "color", None).is_err(), "required color must be rejected, not silently dropped");
    }

    #[test]
    fn graph_add_uses_nodes_array_even_when_other_arrays_come_first() {
        let source = r##"{
  "version": 1,
  "fragments": {
    "card": [
      {"id":"new-text","type":"text","x":1,"y":2,"text":"A","size":12},
      {"id":"new-rect","type":"rect","x":1,"y":2,"width":10,"height":10,"color":"#ffffff"}
    ]
  },
  "nodes": [
    {"id":"g","type":"group","children":[{"id":"new-progress","type":"progress","x":1,"y":2,"width":10,"height":4,"value":50,"color":"#ffffff"}]}
  ]
}"##;
        let added = add_graph_node(source, "text").unwrap();
        let parsed = EditorHitIndex::parse(&added).unwrap_or_else(|e| panic!("{e}\n---\n{added}"));
        assert_eq!(parsed.report().diagnostics.len(), 0, "{added}");
        assert_eq!(parsed.report().config.nodes.len(), 2);
        let id = parsed.report().config.nodes.last().unwrap().id.clone();
        for taken in ["new-text", "new-rect", "new-progress"] {
            assert_ne!(id, taken);
        }
        assert!(added.contains("\"id\":\"new-text-2\""), "{id}\n{added}");
    }

    #[test]
    fn graph_add_handles_empty_nodes_with_trailing_line_comment() {
        let source = "{\n  \"version\": 1,\n  // fragments must stay untouched\n  \"nodes\": [\n    // nothing yet\n  ],\n  \"fragments\": {}\n}";
        let added = add_graph_node(source, "rect").unwrap();
        let parsed = EditorHitIndex::parse(&added).unwrap_or_else(|e| panic!("{e}\n---\n{added}"));
        assert_eq!(parsed.report().diagnostics.len(), 0, "{added}");
        assert_eq!(parsed.report().config.nodes.len(), 1);
        assert!(added.contains("// nothing yet"));
        assert!(added.contains("// fragments must stay untouched"));
    }

    #[test]
    fn graph_edit_by_path_does_not_hit_same_id_in_other_fragment_definition() {
        let valid = r##"{"version":1,"nodes":[{"id":"title","type":"text","x":1,"y":2,"text":"root","size":12},{"id":"ref","type":"fragment","ref":"card","x":0,"y":0}],
            "fragments":{"card":[{"id":"title","type":"text","x":3,"y":4,"text":"fragment","size":12}]}}"##;
        let moved_root = update_graph_property(valid, "$.nodes[0]", "x", Some(&serde_json::json!(11.0))).unwrap();
        assert!(moved_root.contains("\"x\":11"), "{moved_root}");
        let parsed = EditorHitIndex::parse(&moved_root).unwrap();
        assert!(parsed.report().diagnostics.is_empty(), "{:?}", parsed.report().diagnostics);
        assert_eq!(parsed.report().config.nodes[0].x, 11.0);
        let moved_def = update_graph_property(valid, "$.fragments.card[0]", "x", Some(&serde_json::json!(33.0))).unwrap();
        assert!(moved_def.contains("\"x\":33"), "{moved_def}");
        let parsed = EditorHitIndex::parse(&moved_def).unwrap();
        assert_eq!(parsed.report().config.nodes[0].x, 1.0);
        assert!(matches!(&parsed.report().config.nodes[1].kind, NodeKind::Fragment { children, .. } if children[0].x == 33.0));
    }

    #[test]
    fn added_graph_nodes_start_centered_inside_the_safe_area() {
        let added = add_graph_node(DOC, "rect").unwrap();
        let index = EditorHitIndex::parse(&added).unwrap();
        let rect = index.report().config.nodes.last().unwrap();
        assert_eq!((rect.x, rect.y), (200.0, 216.0));
        let radius = 220.0f32;
        for (dx, dy) in [(0.0, 0.0), (80.0, 0.0), (0.0, 48.0), (80.0, 48.0)] {
            let px = rect.x + dx - 240.0;
            let py = rect.y + dy - 240.0;
            assert!((px * px + py * py).sqrt() < radius, "corner ({dx},{dy}) must be inside circle");
        }
        let text = add_graph_node(DOC, "text").unwrap();
        let index = EditorHitIndex::parse(&text).unwrap();
        let label = index.report().config.nodes.last().unwrap();
        assert_eq!((label.x, label.y), (192.0, 252.0));
        assert!(matches!(label.kind, NodeKind::Text { anchor: crate::config::TextAnchor::Bottom, .. }));
        let masked = apply_test_mask(DOC);
        let added = add_graph_node(&masked, "rect").unwrap();
        let index = EditorHitIndex::parse(&added).unwrap();
        let rect = index.report().config.nodes.last().unwrap();
        assert_eq!((rect.x, rect.y), (60.0, 76.0), "custom circle mask center is (100,100)");
    }

    fn apply_test_mask(source: &str) -> String {
        source.replacen("\"version\": 1,", "\"version\": 1, \"mask\": {\"x\":100,\"y\":100,\"radius\":80},", 1)
    }

}
