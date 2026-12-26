//! Source locations and native-canvas picking for the layout editor.
//!
//! Parse one snapshot for both views. The source index preserves comments,
//! escaped keys and original array positions. The hit index follows the
//! validated, expanded scene in paint order. Text, images and data-bound
//! progress are sampled from the real renderer, using the preview's telemetry.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

use image::RgbaImage;

use crate::config::{
    self, CircleMask, Color, Config, ConfigReport, Diagnostic, Direction, Fit, Node, NodeKind,
};
use crate::config_render::ConfigRenderer;
use crate::hud::{HEIGHT, HudState, WIDTH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePosition {
    /// Zero-based UTF-8 byte offset in the original document.
    pub byte: usize,
    /// One-based line, counting LF (including CRLF) as a line break.
    pub line: usize,
    /// One-based UTF-8 byte column, including any leading BOM bytes.
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    pub start: SourcePosition,
    /// Exclusive end, suitable for slicing the original UTF-8 document.
    pub end: SourcePosition,
}

struct SourceValue {
    bytes: Range<usize>,
    children: Children,
}

enum Children {
    Object(BTreeMap<String, SourceValue>),
    Array(Vec<SourceValue>),
    Scalar,
}

/// A group or fragment reference on the route to a painted leaf.
#[derive(Debug, Clone, PartialEq)]
pub struct Ancestor<'a> {
    pub id: &'a str,
    pub source_path: &'a str,
    pub origin: [f32; 2],
    /// The referenced fragment name, if this ancestor is a reference.
    pub fragment: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct NodeHit<'a> {
    pub node: &'a Node,
    /// Location of the leaf definition, shared by all its rendered instances.
    pub span: SourceSpan,
    /// Outermost to innermost. Reference paths distinguish repeated instances.
    pub ancestors: Vec<Ancestor<'a>>,
    /// Top-left/anchor position in native canvas coordinates.
    pub origin: [f32; 2],
    /// Sum of ancestor coordinates, useful for mapping edits to local `x`/`y`.
    pub parent_origin: [f32; 2],
}

#[derive(Debug, Clone)]
pub enum Hit<'a> {
    OutsideCanvas,
    /// Outside the configured circle, even when the mask tint is translucent.
    OutsideCircle {
        span: SourceSpan,
    },
    Node(NodeHit<'a>),
    /// The default background has no corresponding token in the document.
    Background {
        span: Option<SourceSpan>,
    },
}

impl<'a> Hit<'a> {
    /// Only painted leaves are selectable; background and mask hits are metadata.
    pub fn node(&self) -> Option<&NodeHit<'a>> {
        match self {
            Self::Node(node) => Some(node),
            _ => None,
        }
    }
}

/// Smallest half-open rectangle containing the covered native pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PixelBounds {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// A contiguous covered range on row `y`, including `x_start` but not `x_end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PixelRun {
    pub y: u32,
    pub x_start: u32,
    pub x_end: u32,
}

/// One leaf instance's own paint coverage, clipped to the canvas and circle.
/// Runs are sorted by row and x and omit transparent pixels. Later layers do
/// not subtract from this footprint, so an existing selection can be outlined
/// even when another layer overlaps it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NodeCoverage {
    pub bounds: PixelBounds,
    pub runs: Vec<PixelRun>,
}

pub struct EditorHitIndex {
    report: ConfigReport,
    source: SourceValue,
    line_starts: Vec<usize>,
}

impl EditorHitIndex {
    /// Fatal syntax/envelope errors are returned. Local diagnostics remain in
    /// `report()`, and only validated, expanded nodes are considered for picking.
    pub fn parse(source: &str) -> Result<Self, Diagnostic> {
        let report = config::parse_jsonc(source)?;
        let line_starts = std::iter::once(0)
            .chain(
                source
                    .bytes()
                    .enumerate()
                    .filter_map(|(i, b)| (b == b'\n').then_some(i + 1)),
            )
            .collect::<Vec<_>>();
        let mut parser = SpanParser {
            source,
            at: if source.starts_with('\u{feff}') { 3 } else { 0 },
        };
        let root = parser.value().and_then(|value| {
            parser.trivia()?;
            (parser.at == source.len()).then_some(value)
        });
        let source = root.ok_or_else(|| {
            let at = position(&line_starts, parser.at);
            Diagnostic {
                source: None,
                path: "$".into(),
                message: "could not index JSONC source structure".into(),
                line: Some(at.line),
                column: Some(at.column),
            }
        })?;
        Ok(Self {
            report,
            source,
            line_starts,
        })
    }

    pub fn report(&self) -> &ConfigReport {
        &self.report
    }

    /// Resolve exactly one JSON value using the paths emitted by `config`.
    /// For example, `$.nodes[0].x` returns the value token and `$.nodes[0]`
    /// returns the node object. Duplicate members resolve to the last value,
    /// matching serde_json. Absent properties have no span.
    pub fn span(&self, path: &str) -> Option<SourceSpan> {
        let mut rest = path.strip_prefix('$')?;
        let mut value = &self.source;
        while !rest.is_empty() {
            (value, rest) = match (&value.children, rest.as_bytes()) {
                (Children::Object(fields), [b'.', ..]) => {
                    let key = &rest[1..];
                    let end = key.find(['.', '[']).unwrap_or(key.len());
                    (fields.get(&key[..end])?, &key[end..])
                }
                (Children::Object(fields), [b'[', b'"', ..]) => {
                    let end = string_end(rest.as_bytes(), 1)?;
                    let key: String = serde_json::from_str(&rest[1..end]).ok()?;
                    (fields.get(&key)?, rest[end..].strip_prefix(']')?)
                }
                (Children::Array(items), [b'[', ..]) => {
                    let (index, tail) = rest[1..].split_once(']')?;
                    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    (items.get(index.parse::<usize>().ok()?)?, tail)
                }
                _ => return None,
            };
        }
        Some(SourceSpan {
            start: position(&self.line_starts, value.bytes.start),
            end: position(&self.line_starts, value.bytes.end),
        })
    }

    /// Use the preview's telemetry and the same decoded image snapshot.
    /// Keys are the relative `path` values from validated image nodes. Omit
    /// assets the preview could not load. This API opens no layout asset paths.
    /// Text picking supports only `ConfigRenderer`'s built-in font names.
    pub fn rendered<'a, 'images>(
        &'a self,
        state: &HudState,
        images: &'images BTreeMap<PathBuf, RgbaImage>,
    ) -> RenderedHits<'a, 'images> {
        static NO_VIDEOS: std::sync::OnceLock<crate::video::FrameSources> = std::sync::OnceLock::new();
        self.rendered_with_videos(state, images, NO_VIDEOS.get_or_init(BTreeMap::new))
    }

    pub fn rendered_with_videos<'a, 'images>(
        &'a self,
        state: &HudState,
        images: &'images BTreeMap<PathBuf, RgbaImage>,
        videos: &'images crate::video::FrameSources,
    ) -> RenderedHits<'a, 'images> {
        RenderedHits { index: self, state: state.clone(), images, videos, dynamic: RefCell::new(BTreeMap::new()) }
    }
}

/// Paint coverage for one editor preview snapshot.
pub struct RenderedHits<'a, 'images> {
    index: &'a EditorHitIndex,
    state: HudState,
    images: &'images BTreeMap<PathBuf, RgbaImage>,
    videos: &'images crate::video::FrameSources,
    dynamic: RefCell<BTreeMap<LayerKey, Ink>>,
}

/// Decode a PNG supplied by the editor's approved resource reader. The
/// bounds match ConfigRenderer's per-image limits. File I/O and aggregate
/// cache limits remain with the caller.
pub fn decode_hit_png(bytes: &[u8]) -> Result<RgbaImage, image::ImageError> {
    use image::{DynamicImage, ImageDecoder, Limits, codecs::png::PngDecoder};
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let too_large = || {
        image::ImageError::Limits(image::error::LimitError::from_kind(
            image::error::LimitErrorKind::InsufficientMemory,
        ))
    };
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(too_large());
    }
    let decoder = PngDecoder::with_limits(std::io::Cursor::new(bytes), limits)?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > 8 * 1024 * 1024 || decoder.total_bytes() > 64 * 1024 * 1024 {
        return Err(too_large());
    }
    DynamicImage::from_decoder(decoder).map(DynamicImage::into_rgba8)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct LayerKey {
    source_path: String,
    origin: [u32; 2],
}

impl LayerKey {
    fn new(node: &Node, origin: [f32; 2]) -> Self {
        Self {
            source_path: node.source_path.clone(),
            origin: origin.map(f32::to_bits),
        }
    }
}

struct Ink {
    bits: Vec<u64>,
    area: Option<[u32; 4]>,
}

impl Ink {
    fn contains(&self, x: u32, y: u32) -> bool {
        let pixel = (y * WIDTH + x) as usize;
        self.bits[pixel / 64] & (1 << (pixel % 64)) != 0
    }
}

fn is_dynamic(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Text { .. } | NodeKind::Progress { gauge:Some(_), .. } | NodeKind::Progress { data: Some(_), .. }
    )
}

// Conservative native pixel bounds. Exact membership is determined separately.
fn search_area(kind: &NodeKind, [x, y]: [f32; 2]) -> Option<[u32; 4]> {
    let [left, top, right, bottom] = match kind {
        NodeKind::Rect { width, height, .. }
        | NodeKind::Arrow { width, height, .. }
        | NodeKind::Progress { width, height, .. }
        | NodeKind::Image { width, height, .. }
        | NodeKind::Video { width, height, .. } => [x, y, x + width, y + height],
        NodeKind::Icon { size, .. } => {
            let pad = (size / 8.0).max(1.0) / 2.0;
            [x - pad, y - pad, x + size + pad, y + size + pad]
        }
        NodeKind::Line { x2, y2, width, .. } => {
            let radius = width / 2.0;
            [
                x.min(x + x2) - radius,
                y.min(y + y2) - radius,
                x.max(x + x2) + radius,
                y.max(y + y2) + radius,
            ]
        }
        NodeKind::Polygon { points, .. } => points.iter().fold(
            [
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ],
            |[l, t, r, b], [px, py]| [l.min(x + px), t.min(y + py), r.max(x + px), b.max(y + py)],
        ),
        // Renderer clips all text ink at the rounded left and top, and at
        // the rounded right edge if a text box width is specified.
        NodeKind::Text { width, anchor, .. } => [
            x.round(),
            if *anchor == config::TextAnchor::Bottom { 0.0 } else { y.round() },
            width.map_or(WIDTH as f32, |w| (x + w).round()),
            HEIGHT as f32,
        ],
        NodeKind::Group { .. } | NodeKind::Fragment { .. } => return None,
    };
    let area = [
        (left.floor() as u32).min(WIDTH),
        (top.floor() as u32).min(HEIGHT),
        (right.ceil() as u32).saturating_add(1).min(WIDTH),
        (bottom.ceil() as u32).saturating_add(1).min(HEIGHT),
    ];
    (area[0] < area[2] && area[1] < area[3]).then_some(area)
}

impl<'a> RenderedHits<'a, '_> {
    /// Pick a native canvas pixel. For a scaled preview, map the pointer into
    /// the canvas and floor each coordinate before calling this method.
    pub fn hit_test(&self, x: i32, y: i32) -> Hit<'a> {
        self.hit_at(x, y, false, 0)
    }

    /// Gestures select within the layout rectangle, including transparent pixels.
    pub fn hit_layout_box(&self, x: i32, y: i32) -> Hit<'a> {
        self.hit_layout_layer(x, y, 0)
    }

    pub fn hit_layout_layer(&self, x: i32, y: i32, depth: usize) -> Hit<'a> {
        self.hit_at(x, y, true, depth)
    }

    /// Resolve one already selected node instance without needing a glyph
    /// pixel under the cursor. The route disambiguates repeated fragment
    /// definitions, and geometry remains tied to the current render state.
    pub fn hit_layout_path(&self, path: &str, route: &[&str]) -> Option<NodeHit<'a>> {
        let mut nodes = self.index.report.config.nodes.as_slice();
        let mut parent_origin = [0.0f32; 2];
        let mut ancestors = Vec::with_capacity(route.len());
        for source_path in route {
            let node = nodes.iter().find(|node| node.source_path == *source_path)?;
            if node.hidden {return None;}
            let origin = [parent_origin[0] + node.x, parent_origin[1] + node.y];
            let fragment = match &node.kind {
                NodeKind::Group { children } => {
                    nodes = children;
                    None
                }
                NodeKind::Fragment { reference, children } => {
                    nodes = children;
                    Some(reference.as_str())
                }
                _ => return None,
            };
            ancestors.push(Ancestor {
                id: &node.id,
                source_path: &node.source_path,
                origin,
                fragment,
            });
            parent_origin = origin;
        }
        let node = nodes.iter().find(|node| node.source_path == path)?;
        if node.hidden {return None;}
        let origin = [parent_origin[0] + node.x, parent_origin[1] + node.y];
        let span = self.index.span(&node.source_path)?;
        Some(NodeHit {
            node,
            span,
            ancestors,
            origin,
            parent_origin,
        })
    }

    fn hit_at(&self, x: i32, y: i32, layout: bool, mut depth: usize) -> Hit<'a> {
        if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
            return Hit::OutsideCanvas;
        }
        let sample = Sample {
            pixel: [x as f32, y as f32],
        };
        if !self.inside_circle(sample)
            && let Some(span) = self.index.span("$.mask")
        {
            return Hit::OutsideCircle { span };
        }
        self.pick(
            &self.index.report.config.nodes,
            [0.0; 2],
            sample,
            &mut Vec::new(),
            layout,
            &mut depth,
        )
        .map_or_else(
            || Hit::Background {
                span: self.index.span("$.background"),
            },
            Hit::Node,
        )
    }

    /// Compute coverage for a hit using this snapshot's telemetry and images.
    pub fn coverage(&self, hit: &NodeHit<'_>) -> Option<NodeCoverage> {
        // Resolve by instance route so callers cannot accidentally use a stale
        // position or node from a different parsed layout.
        let route: Vec<_> = hit.ancestors.iter().map(|a| a.source_path).collect();
        self.coverage_for_path(&hit.node.source_path, &route)
    }

    /// Resolve a selected leaf by its definition path and the outermost-first
    /// ancestor paths returned by picking. Empty or invisible leaves have no
    /// coverage. A fragment definition can occur on multiple distinct routes.
    pub fn coverage_for_path(
        &self,
        source_path: &str,
        ancestor_paths: &[&str],
    ) -> Option<NodeCoverage> {
        let mut nodes = self.index.report.config.nodes.as_slice();
        let mut origin = [0.0; 2];
        for &path in ancestor_paths {
            let ancestor = nodes.iter().find(|node| node.source_path == path)?;
            origin = [origin[0] + ancestor.x, origin[1] + ancestor.y];
            nodes = match &ancestor.kind {
                NodeKind::Group { children } | NodeKind::Fragment { children, .. } => children,
                _ => return None,
            };
        }
        let node = nodes.iter().find(|node| node.source_path == source_path)?;
        let origin = [origin[0] + node.x, origin[1] + node.y];
        if is_dynamic(&node.kind) {
            let key = self.ensure_ink(node, origin);
            let cache = self.dynamic.borrow();
            let ink = &cache[&key];
            return self.collect_coverage(ink.area?, |x, y| ink.contains(x, y));
        }
        let mut area = search_area(&node.kind, origin)?;
        if let NodeKind::Video { width, height, .. } = &node.kind {
            area[2] = (origin[0] + *width).ceil().clamp(0.0, WIDTH as f32) as u32;
            area[3] = (origin[1] + *height).ceil().clamp(0.0, HEIGHT as f32) as u32;
            return self.collect_coverage(area, |x, y| {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                px >= origin[0] && px < origin[0] + *width
                    && py >= origin[1] && py < origin[1] + *height
            });
        }
        if let NodeKind::Image { path, width, height, fit } = &node.kind {
            let image = self.images.get(path)?;
            return self.collect_coverage(area, |x, y| {
                Sample::new(x, y).image([origin[0], origin[1], *width, *height], image, *fit)
            });
        }
        let frame = self.paint_coverage(node, origin);
        self.collect_coverage(area, |x, y| frame.get_pixel(x, y).0[0] != 0)
    }

    fn collect_coverage(
        &self,
        [x_min, y_min, x_max, y_max]: [u32; 4],
        covered: impl Fn(u32, u32) -> bool,
    ) -> Option<NodeCoverage> {
        let mut left = WIDTH;
        let mut right = 0;
        let mut runs = Vec::new();
        let mut record = |y, x_start, x_end| {
            left = left.min(x_start);
            right = right.max(x_end);
            runs.push(PixelRun { y, x_start, x_end });
        };
        for y in y_min..y_max {
            let mut start = None;
            for x in x_min..x_max {
                if covered(x, y) && self.inside_circle(Sample::new(x, y)) {
                    start.get_or_insert(x);
                } else if let Some(x_start) = start.take() {
                    record(y, x_start, x);
                }
            }
            if let Some(x_start) = start {
                record(y, x_start, x_max);
            }
        }
        let y = runs.first()?.y;
        let bottom = runs.last()?.y + 1;
        Some(NodeCoverage {
            bounds: PixelBounds {
                x: left,
                y,
                width: right - left,
                height: bottom - y,
            },
            runs,
        })
    }

    fn inside_circle(&self, sample: Sample) -> bool {
        self.index
            .report
            .config
            .mask
            .is_none_or(|CircleMask { x, y, radius, .. }| {
                let [cx, cy] = sample.center();
                let (dx, dy) = (cx - x, cy - y);
                dx * dx + dy * dy <= radius * radius
            })
    }

    fn pick(
        &self,
        nodes: &'a [Node],
        parent_origin: [f32; 2],
        sample: Sample,
        ancestors: &mut Vec<Ancestor<'a>>,
        layout: bool,
        depth: &mut usize,
    ) -> Option<NodeHit<'a>> {
        for node in nodes.iter().rev() {
            if node.hidden || node.locked { continue; }
            let origin = [parent_origin[0] + node.x, parent_origin[1] + node.y];
            let container = match &node.kind {
                NodeKind::Group { children } => Some((children, None)),
                NodeKind::Fragment {
                    reference,
                    children,
                } => Some((children, Some(reference.as_str()))),
                _ => None,
            };
            if let Some((children, fragment)) = container {
                ancestors.push(Ancestor {
                    id: &node.id,
                    source_path: &node.source_path,
                    origin,
                    fragment,
                });
                let hit = self.pick(children, origin, sample, ancestors, layout, depth);
                ancestors.pop();
                if hit.is_some() {
                    return hit;
                }
            } else if (if layout && !matches!(node.kind,NodeKind::Progress{gauge:Some(_),..}) {
                self.layout_bounds(node, origin).is_some_and(|b| {
                    let [x, y] = sample.pixel.map(|p| p as u32);
                    (b.x..b.x + b.width).contains(&x) && (b.y..b.y + b.height).contains(&y)
                })
            } else { self.covers(node, origin, sample) })
                && let Some(span) = self.index.span(&node.source_path)
            {
                if *depth > 0 { *depth -= 1; continue; }
                return Some(NodeHit {
                    node,
                    span,
                    ancestors: ancestors.clone(),
                    origin,
                    parent_origin,
                });
            }
        }
        None
    }

    pub fn layout_bounds(&self, node: &Node, origin: [f32; 2]) -> Option<PixelBounds> {
        let area = if matches!(&node.kind, NodeKind::Text { .. }) {
            let [x, y, w, h] = ConfigRenderer::editor_text_layout_bounds(node, origin, &self.state)?;
            [x.floor().max(0.0) as u32, y.floor().max(0.0) as u32,
             (x + w).ceil().max(0.0) as u32, (y + h).ceil().max(0.0) as u32]
        } else if let NodeKind::Rect { width, height, .. }
            | NodeKind::Arrow { width, height, .. }
            | NodeKind::Progress { width, height, .. }
            | NodeKind::Image { width, height, .. }
            | NodeKind::Video { width, height, .. } = &node.kind
        {
            // Half-open layout boxes do not include the raster search margin.
            [origin[0].floor() as u32, origin[1].floor() as u32,
             (origin[0] + *width).ceil() as u32, (origin[1] + *height).ceil() as u32]
        } else {
            search_area(&node.kind, origin)?
        };
        let [l, t, r, b] = [area[0].min(WIDTH), area[1].min(HEIGHT), area[2].min(WIDTH), area[3].min(HEIGHT)];
        (l < r && t < b).then(|| PixelBounds { x: l, y: t, width: r - l, height: b - t })
    }

    fn covers(&self, node: &Node, origin: [f32; 2], sample: Sample) -> bool {
        match &node.kind {
            NodeKind::Image { path, width, height, fit } => self.images.get(path).is_some_and(|image| {
                sample.image([origin[0], origin[1], *width, *height], image, *fit)
            }),
            NodeKind::Video { width, height, .. } => {
                let x = sample.pixel[0]; let y = sample.pixel[1];
                x >= origin[0] && x < origin[0] + *width && y >= origin[1] && y < origin[1] + *height
            },
            NodeKind::Text { .. } | NodeKind::Progress { gauge:Some(_), .. } | NodeKind::Progress { data: Some(_), .. } => {
                self.dynamic_coverage(node, origin, sample)
            }
            _ => covers(&node.kind, origin, sample),
        }
    }

    fn dynamic_coverage(&self, node: &Node, origin: [f32; 2], sample: Sample) -> bool {
        let [x, y] = sample.pixel.map(|p| p as u32);
        if !search_area(&node.kind, origin).is_some_and(|[left, top, right, bottom]| {
            (left..right).contains(&x) && (top..bottom).contains(&y)
        }) {
            return false;
        }
        let key = self.ensure_ink(node, origin);
        self.dynamic.borrow()[&key].contains(x, y)
    }

    fn ensure_ink(&self, node: &Node, origin: [f32; 2]) -> LayerKey {
        let key = LayerKey::new(node, origin);
        let mut cache = self.dynamic.borrow_mut();
        if cache.contains_key(&key) {
            return key;
        }
        let mut ink = Ink {
            bits: vec![0; (WIDTH as usize * HEIGHT as usize).div_ceil(64)],
            area: None,
        };
        if let Some([left, top, right, bottom]) = search_area(&node.kind, origin) {
            let frame = self.paint_coverage(node, origin);
            let mut tight = [WIDTH, HEIGHT, 0, 0];
            for y in top..bottom {
                let row = (y * WIDTH) as usize;
                let rgb = &frame.as_raw()[(row + left as usize) * 3..(row + right as usize) * 3];
                for (i, pixel) in rgb.chunks_exact(3).enumerate() {
                    if pixel[0] != 0 {
                        let x = left + i as u32;
                        let pos = row + x as usize;
                        ink.bits[pos / 64] |= 1 << (pos % 64);
                        tight = [tight[0].min(x), tight[1].min(y), tight[2].max(x + 1), y + 1];
                    }
                }
            }
            ink.area = (tight[0] < tight[2]).then_some(tight);
        }
        // Bound retained bitsets to ~1.8 MiB per snapshot.
        if cache.len() == 64 {
            cache.clear();
        }
        cache.insert(LayerKey::new(node, origin), ink);
        key
    }

    fn paint_coverage(&self, node: &Node, origin: [f32; 2]) -> image::RgbImage {
        let mut layer = node.clone();
        [layer.x, layer.y] = origin;
        // White on black reveals nonzero effective alpha, including black ink
        // and glyphs whose antialiasing rounds down to zero at low opacity.
        let white = |color: &mut Color| color.0[..3].fill(255);
        match &mut layer.kind {
            NodeKind::Rect { color, .. }
            | NodeKind::Polygon { color, .. }
            | NodeKind::Line { color, .. }
            | NodeKind::Arrow { color, .. }
            | NodeKind::Icon { color, .. }
            | NodeKind::Text { color, .. } => white(color),
            NodeKind::Progress {
                color, background, gauge, ..
            } => {
                white(color);
                if let Some(spec) = gauge {
                    white(&mut spec.alert);
                    white(&mut spec.mid);
                    if let Some(pointer)=&mut spec.pointer {white(pointer);}
                }
                if let Some(track) = background {
                    white(track);
                }
            }
            _ => unreachable!("only non-image painted leaves use a raster"),
        }
        let config = Config {
            background_media: None,
            background_view: config::BackgroundView::default(),
            version: config::VERSION,
            background: Color([0, 0, 0, 255]),
            mask: None,
            nodes: vec![layer],
            fragments: BTreeMap::new(),
        };
        ConfigRenderer::from_editor(config, "", self.images).render(&self.state)
    }
}

fn position(line_starts: &[usize], byte: usize) -> SourcePosition {
    let line = line_starts.partition_point(|&start| start <= byte);
    SourcePosition {
        byte,
        line,
        column: byte - line_starts[line - 1] + 1,
    }
}

/// This pass runs after config's JSONC/serde syntax validation and inherits its
/// document size and parser nesting limits. It records original token ranges.
struct SpanParser<'a> {
    source: &'a str,
    at: usize,
}

impl SpanParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.at).copied()
    }

    fn trivia(&mut self) -> Option<()> {
        let bytes = self.source.as_bytes();
        loop {
            match bytes.get(self.at..)? {
                [b' ' | b'\t' | b'\r' | b'\n', ..] => self.at += 1,
                [b'/', b'/', ..] => {
                    self.at += 2;
                    while self.peek().is_some_and(|b| !matches!(b, b'\r' | b'\n')) {
                        self.at += 1;
                    }
                }
                [b'/', b'*', ..] => {
                    self.at += 2;
                    while !bytes.get(self.at..)?.starts_with(b"*/") {
                        self.at += 1;
                    }
                    self.at += 2;
                }
                _ => return Some(()),
            }
        }
    }

    fn value(&mut self) -> Option<SourceValue> {
        self.trivia()?;
        let start = self.at;
        let children = match self.peek()? {
            b'{' => {
                self.at += 1;
                let mut fields = BTreeMap::new();
                self.members(b'}', |parser| {
                    let end = string_end(parser.source.as_bytes(), parser.at)?;
                    let key = serde_json::from_str(&parser.source[parser.at..end]).ok()?;
                    parser.at = end;
                    parser.trivia()?;
                    if parser.peek()? != b':' {
                        return None;
                    }
                    parser.at += 1;
                    fields.insert(key, parser.value()?);
                    Some(())
                })?;
                Children::Object(fields)
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                self.members(b']', |parser| {
                    items.push(parser.value()?);
                    Some(())
                })?;
                Children::Array(items)
            }
            b'"' => {
                self.at = string_end(self.source.as_bytes(), start)?;
                Children::Scalar
            }
            b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                while self
                    .peek()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
                {
                    self.at += 1;
                }
                Children::Scalar
            }
            _ => return None,
        };
        Some(SourceValue {
            bytes: start..self.at,
            children,
        })
    }

    fn members(
        &mut self,
        close: u8,
        mut member: impl FnMut(&mut Self) -> Option<()>,
    ) -> Option<()> {
        loop {
            self.trivia()?;
            if self.peek()? == close {
                self.at += 1;
                return Some(());
            }
            member(self)?;
            self.trivia()?;
            match self.peek()? {
                b',' => self.at += 1,
                b if b == close => {
                    self.at += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
}

fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut at = start + 1;
    loop {
        match bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    pixel: [f32; 2],
}

impl Sample {
    fn new(x: u32, y: u32) -> Self {
        Self {
            pixel: [x as f32, y as f32],
        }
    }

    fn center(self) -> [f32; 2] {
        [self.pixel[0] + 0.5, self.pixel[1] + 0.5]
    }

    fn rectangle(self, [x, y, w, h]: [f32; 4], radius: f32) -> bool {
        let [px, py] = self.center();
        if w <= 0.0 || h <= 0.0 || !(x..x + w).contains(&px) || !(y..y + h).contains(&py) {
            return false;
        }
        let radius = radius.min(w / 2.0).min(h / 2.0);
        let (px, py) = (px - x, py - y);
        let dx = px - px.clamp(radius, w - radius);
        let dy = py - py.clamp(radius, h - radius);
        dx * dx + dy * dy <= radius * radius
    }

    fn polygon(self, points: &[[f32; 2]]) -> bool {
        // Same integer row samples and inclusive spans as config_render.
        let [x, y] = self.pixel;
        let contains_x = |left: f32, right: f32| left.ceil() <= x && x <= right.floor();
        let mut intersections = Vec::new();
        for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
            if a[1] == b[1] {
                if y == a[1] && contains_x(a[0].min(b[0]), a[0].max(b[0])) {
                    return true;
                }
                continue;
            }
            let (top, bottom) = if a[1] < b[1] { (a, b) } else { (b, a) };
            if y == bottom[1] && x == bottom[0] {
                return true;
            }
            if top[1] <= y && y < bottom[1] {
                intersections
                    .push(top[0] + (y - top[1]) / (bottom[1] - top[1]) * (bottom[0] - top[0]));
            }
        }
        intersections.sort_unstable_by(f32::total_cmp);
        intersections
            .chunks_exact(2)
            .any(|pair| contains_x(pair[0], pair[1]))
    }

    fn line(self, [ax, ay]: [f32; 2], [bx, by]: [f32; 2], width: f32) -> bool {
        let radius = width / 2.0;
        let [cx, cy] = self.center();
        if !(ax.min(bx) - radius + 0.5..ax.max(bx) + radius + 0.5).contains(&cx)
            || !(ay.min(by) - radius + 0.5..ay.max(by) + radius + 0.5).contains(&cy)
        {
            return false;
        }
        let [dx, dy] = [bx - ax, by - ay];
        let len2 = dx * dx + dy * dy;
        let [vx, vy] = [self.pixel[0] - ax, self.pixel[1] - ay];
        let t = if len2 == 0.0 {
            0.0
        } else {
            ((vx * dx + vy * dy) / len2).clamp(0.0, 1.0)
        };
        (vx - t * dx).powi(2) + (vy - t * dy).powi(2) <= radius * radius
    }

    fn arrow(self, [x, y, w, h]: [f32; 4], direction: Direction) -> bool {
        let shape = [
            [0.0, 0.32],
            [0.55, 0.32],
            [0.55, 0.0],
            [1.0, 0.5],
            [0.55, 1.0],
            [0.55, 0.68],
            [0.0, 0.68],
        ];
        self.polygon(&shape.map(|[u, v]| {
            let [a, b] = match direction {
                Direction::Right => [u, v],
                Direction::Left => [1.0 - u, v],
                Direction::Down => [v, u],
                Direction::Up => [v, 1.0 - u],
            };
            [x + a * (w - 1.0).max(0.0), y + b * (h - 1.0).max(0.0)]
        }))
    }

    fn image(self, [x, y, w, h]: [f32; 4], image: &RgbaImage, fit: Fit) -> bool {
        let (iw, ih) = image.dimensions();
        if iw == 0 || ih == 0 {
            return false;
        }
        let (width, height) = (iw as f32, ih as f32);
        let (draw_w, draw_h) = match fit {
            Fit::Fill => (w, h),
            Fit::Center => (width, height),
            Fit::Cover | Fit::Contain => {
                let (sx, sy) = (w / width, h / height);
                let scale = if fit == Fit::Cover {
                    sx.max(sy)
                } else {
                    sx.min(sy)
                };
                (width * scale, height * scale)
            }
        };
        let left = x + (w - draw_w) / 2.0;
        let top = y + (h - draw_h) / 2.0;
        let [px, py] = self.center();
        if !(left.max(x)..(left + draw_w).min(x + w)).contains(&px)
            || !(top.max(y)..(top + draw_h).min(y + h)).contains(&py)
        {
            return false;
        }
        let sx = ((px - left) / draw_w * width) as u32;
        let sy = ((py - top) / draw_h * height) as u32;
        image.get_pixel(sx.min(iw - 1), sy.min(ih - 1)).0[3] != 0
    }

    fn icon(self, [x, y]: [f32; 2], size: f32, name: &str) -> bool {
        let bounds = [x, y, size, size];
        let edge = (size - 1.0).max(0.0);
        let point = |u: f32, v: f32| [x + u * edge, y + v * edge];
        let stroke = (size / 8.0).max(1.0);
        match name {
            "arrow" | "arrow_right" => self.arrow(bounds, Direction::Right),
            "arrow_left" => self.arrow(bounds, Direction::Left),
            "arrow_up" => self.arrow(bounds, Direction::Up),
            "arrow_down" => self.arrow(bounds, Direction::Down),
            "triangle" => self.polygon(&[point(0.5, 0.0), point(1.0, 1.0), point(0.0, 1.0)]),
            "dot" => self.rectangle(bounds, size / 2.0),
            "check" => {
                self.line(point(0.15, 0.52), point(0.40, 0.78), stroke)
                    || self.line(point(0.40, 0.78), point(0.85, 0.22), stroke)
            }
            "cross" => {
                self.line(point(0.2, 0.2), point(0.8, 0.8), stroke)
                    || self.line(point(0.8, 0.2), point(0.2, 0.8), stroke)
            }
            _ => false,
        }
    }
}

fn covers(kind: &NodeKind, [x, y]: [f32; 2], sample: Sample) -> bool {
    match kind {
        NodeKind::Rect {
            width,
            height,
            color,
        } => color.0[3] != 0 && sample.rectangle([x, y, *width, *height], 0.0),
        NodeKind::Polygon { points, color } => {
            color.0[3] != 0
                && sample.polygon(
                    &points
                        .iter()
                        .map(|p| [x + p[0], y + p[1]])
                        .collect::<Vec<_>>(),
                )
        }
        NodeKind::Line {
            x2,
            y2,
            width,
            color,
        } => color.0[3] != 0 && sample.line([x, y], [x + x2, y + y2], *width),
        NodeKind::Arrow {
            direction,
            width,
            height,
            color,
        } => color.0[3] != 0 && sample.arrow([x, y, *width, *height], *direction),
        NodeKind::Icon { name, size, color } => color.0[3] != 0 && sample.icon([x, y], *size, name),
        NodeKind::Progress {
            width,
            height,
            data: None,
            gauge: None,
            value,
            fallback,
            color,
            background,
            min,
            max,
            direction,
            radius,
        } => {
            let bounds = [x, y, *width, *height];
            if background.is_some_and(|track| track.0[3] != 0) && sample.rectangle(bounds, *radius)
            {
                return true;
            }
            if color.0[3] == 0 {
                return false;
            }
            let Some(value) = value.or(*fallback) else {
                return false;
            };
            let fraction = ((f64::from(value) - f64::from(*min))
                / (f64::from(*max) - f64::from(*min)))
            .clamp(0.0, 1.0);
            let horizontal = (f64::from(*width) * fraction).floor() as f32;
            let vertical = (f64::from(*height) * fraction).floor() as f32;
            let filled = if fraction == 1.0 {
                bounds
            } else {
                match direction {
                    Direction::Right => [x, y, horizontal, *height],
                    Direction::Left => [x + *width - horizontal, y, horizontal, *height],
                    Direction::Down => [x, y, *width, vertical],
                    Direction::Up => [x, y + *height - vertical, *width, vertical],
                }
            };
            sample.rectangle(filled, *radius)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(source: &str, span: SourceSpan) -> &str {
        &source[span.start.byte..span.end.byte]
    }

    fn picked(index: &EditorHitIndex, x: i32, y: i32) -> NodeHit<'_> {
        match index
            .rendered(&HudState::default(), &BTreeMap::new())
            .hit_test(x, y)
        {
            Hit::Node(hit) => hit,
            other => panic!("expected node at ({x}, {y}), got {other:?}"),
        }
    }

    #[test]
    fn source_spans_follow_structure_and_original_offsets() {
        let source = concat!(
            "\u{feff}{\r\n",
            r##"  "version":1, /* {"id":"real"} */"##,
            "\r\n",
            r##"  "n\u006fdes": [null, {"type":"text", "id":"real", "text":"中文 // /* [ ] { } \"id\":\"real\"", "x":2,"\u0078":1e1,},],"##,
            "\r\n}",
        );
        let index = EditorHitIndex::parse(&source).unwrap();
        assert_eq!(index.report().diagnostics[0].path, "$.nodes[0]");
        let span = index.span("$.nodes[1]").unwrap();
        assert_eq!(index.report().config.nodes[0].source_path, "$.nodes[1]");
        assert_eq!(index.report().config.nodes[0].x, 10.0);
        assert_eq!(span.start.line, 3);
        assert!(token(source, span).starts_with(r#"{"type":"text""#));
        let x = index.span("$.nodes[1].x").unwrap();
        assert_eq!(token(&source, x), "1e1");
        assert_eq!(
            x.start.column,
            source[..x.start.byte].rsplit('\n').next().unwrap().len() + 1
        );
        assert_eq!(token(&source, index.span("$.nodes[0]").unwrap()), "null");
        assert!(index.span("$.nodes[1].y").is_none());
        assert!(EditorHitIndex::parse(r#"{"version":1,"nodes":[,]}"#).is_err());
    }

    #[test]
    fn duplicated_member_replaces_its_entire_subtree() {
        let index = EditorHitIndex::parse(r##"{"version":1,"nodes":[{"id":"old","type":"rect","x":10,"width":2,"height":2,"color":"#ffffff"}],"nodes":[{"id":"new","type":"rect","width":2,"height":2,"color":"#ffffff"}]}"##).unwrap();
        assert!(index.span("$.nodes[0].x").is_none());
        assert_eq!(picked(&index, 0, 0).node.id, "new");
        let images = BTreeMap::new();
        let preview = index.rendered(&HudState::default(), &images);
        assert!(matches!(
            preview.hit_test(10, 0),
            Hit::Background { span: None }
        ));
    }

    #[test]
    fn instances_share_definition_and_keep_their_reference_routes() {
        let source = r##"{
            "version":1,
            "fragments":{
                "outer":[{"id":"g","type":"group","x":3,"y":-1,"children":[
                    {"id":"inner-ref","type":"fragment","ref":"inner-card","x":2,"y":4}
                ]}],
                "inner\u002dcard":[{"id":"leaf","type":"rect","x":1,"y":2,"width":3,"height":3,"color":"#ffffff"}]
            },
            "nodes":[
                {"id":"a","type":"fragment","ref":"outer","x":10,"y":20},
                {"id":"b","type":"fragment","ref":"outer","x":20,"y":20}
            ]
        }"##;
        let index = EditorHitIndex::parse(source).unwrap();
        let a = picked(&index, 16, 25);
        let b = picked(&index, 26, 25);
        assert_eq!(a.span, b.span);
        assert_eq!(a.node.source_path, r#"$.fragments["inner-card"][0]"#);
        assert_eq!(
            token(source, a.span),
            r##"{"id":"leaf","type":"rect","x":1,"y":2,"width":3,"height":3,"color":"#ffffff"}"##
        );
        assert_eq!(a.origin, [16.0, 25.0]);
        assert_eq!(b.parent_origin, [25.0, 23.0]);
        assert_eq!(
            a.ancestors.iter().map(|n| n.id).collect::<Vec<_>>(),
            ["a", "g", "inner-ref"]
        );
        assert_eq!(b.ancestors[0].source_path, "$.nodes[1]");
        assert_eq!(b.ancestors[2].fragment, Some("inner-card"));
        assert_eq!(b.ancestors[2].origin, b.parent_origin);
        let images = BTreeMap::new();
        let preview = index.rendered(&HudState::default(), &images);
        assert_eq!(
            preview.coverage(&a).unwrap().bounds,
            PixelBounds {
                x: 16,
                y: 25,
                width: 3,
                height: 3,
            }
        );
        assert_eq!(preview.coverage(&b).unwrap().bounds.x, 26);
        assert!(
            preview
                .coverage_for_path(&a.node.source_path, &[])
                .is_none()
        );
    }

    #[test]
    fn topmost_leaf_mask_and_background_use_render_order() {
        let source = r##"{
            "version":1,"background":"#102030",
            "mask":{"x":10.5,"y":10.5,"radius":8,"color":"#00000080"},
            "nodes":[
                {"id":"bottom","type":"rect","width":14,"height":14,"color":"#ffffff"},
                {"id":"group","type":"group","x":7,"y":7,"children":[
                    {"id":"top","type":"rect","width":4,"height":4,"color":"#ffffff80"}
                ]},
                {"id":"clear","type":"rect","width":30,"height":30,"color":"#ffffff00"}
            ]
        }"##;
        let index = EditorHitIndex::parse(source).unwrap();
        assert_eq!(picked(&index, 10, 10).node.id, "top");
        assert_eq!(picked(&index, 11, 10).node.id, "bottom");
        assert_eq!(picked(&index, 2, 10).node.id, "bottom");
        let images = BTreeMap::new();
        let preview = index.rendered(&HudState::default(), &images);
        assert!(
            matches!(preview.hit_test(1, 10), Hit::OutsideCircle { span } if token(source, span).starts_with("{\"x\":10.5"))
        );
        assert!(
            matches!(preview.hit_test(18, 10), Hit::Background { span: Some(span) } if token(source, span) == "\"#102030\"")
        );
        assert!(preview.hit_test(18, 10).node().is_none());
        assert!(preview.hit_test(1, 10).node().is_none());
        let bottom = preview.coverage_for_path("$.nodes[0]", &[]).unwrap();
        assert_eq!(
            bottom.bounds,
            PixelBounds {
                x: 2,
                y: 2,
                width: 12,
                height: 12
            }
        );
        assert_eq!(
            bottom.runs.iter().find(|run| run.y == 10),
            Some(&PixelRun {
                y: 10,
                x_start: 2,
                x_end: 14,
            })
        );
        assert!(preview.coverage_for_path("$.background", &[]).is_none());
        assert!(preview.coverage_for_path("$.mask", &[]).is_none());
        assert!(preview.coverage_for_path("$.nodes[1]", &[]).is_none());
        assert!(preview.coverage_for_path("$.nodes[2]", &[]).is_none());
        assert!(matches!(preview.hit_test(-1, 0), Hit::OutsideCanvas));
        assert!(matches!(
            preview.hit_test(WIDTH as i32, 0),
            Hit::OutsideCanvas
        ));
    }

    #[test]
    fn supplied_png_obeys_transparency_and_containment() {
        use image::{DynamicImage, ImageFormat, Rgba};
        let index = EditorHitIndex::parse(
            r##"{"version":1,"nodes":[
            {"id":"under","type":"rect","width":4,"height":4,"color":"#ffffff"},
            {"id":"asset","type":"image","path":"asset.png","width":4,"height":4,"fit":"contain"}
        ]}"##,
        )
        .unwrap();
        let mut image = RgbaImage::new(2, 1);
        image.put_pixel(0, 0, Rgba([0, 0, 0, 1]));
        let mut png = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(image)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let images = BTreeMap::from([(
            PathBuf::from("asset.png"),
            decode_hit_png(png.get_ref()).unwrap(),
        )]);
        let preview = index.rendered(&HudState::default(), &images);
        for (x, y, id) in [
            (0, 0, "under"),
            (0, 1, "asset"),
            (2, 1, "under"),
            (0, 3, "under"),
        ] {
            assert!(matches!(preview.hit_test(x, y), Hit::Node(hit) if hit.node.id == id));
        }
        let coverage = preview.coverage_for_path("$.nodes[1]", &[]).unwrap();
        assert_eq!(
            coverage.bounds,
            PixelBounds {
                x: 0,
                y: 1,
                width: 2,
                height: 2
            }
        );
        assert_eq!(
            coverage.runs,
            [
                PixelRun {
                    y: 1,
                    x_start: 0,
                    x_end: 2
                },
                PixelRun {
                    y: 2,
                    x_start: 0,
                    x_end: 2
                }
            ]
        );
        assert!(
            index
                .rendered(&HudState::default(), &BTreeMap::new())
                .coverage_for_path("$.nodes[1]", &[])
                .is_none()
        );
        assert_eq!(picked(&index, 0, 1).node.id, "under");
        assert!(decode_hit_png(b"not PNG").is_err());
    }

    #[test]
    fn selected_text_path_keeps_geometry_after_a_resize() {
        let index = EditorHitIndex::parse(r##"{"version":1,"nodes":[
            {"id":"group","type":"group","x":10,"y":20,"children":[
                {"id":"label","type":"text","text":"A中","x":5,"y":90,"size":24,"color":"#ffffff","font":"metric"}
            ]}
        ]}"##).unwrap();
        let images = BTreeMap::new();
        let rendered = index.rendered(&HudState::default(), &images);
        let hit = rendered.hit_layout_path("$.nodes[0].children[0]", &["$.nodes[0]"]).unwrap();
        assert_eq!(hit.origin, [15.0, 110.0]);
        assert_eq!(hit.ancestors.len(), 1);
        let bounds = rendered.layout_bounds(hit.node, hit.origin).unwrap();
        assert!(bounds.width > 0 && bounds.height > 0);
        assert_eq!(bounds.y, 110);
        assert!(rendered.hit_layout_path("$.nodes[0].children[0]", &[]).is_none());
    }

    #[test]
    fn gauges_do_not_intercept_their_empty_center_or_locked_layers() {
        let source=r##"{"version":1,"mask":"none","nodes":[
           {"id":"behind","type":"rect","width":480,"height":480,"color":"#ffffff"},
           {"id":"dial","type":"progress","gauge":"arc","width":400,"height":400,"x":40,"y":40,"color":"#00ff00","value":100}
        ]}"##;
        for attr in ["",r#""hidden":true,"#,r#""locked":true,"#] {
            let text=source.replace(r#""gauge":"arc""#,&format!(r#"{attr}"gauge":"arc""#));
            let index=EditorHitIndex::parse(&text).unwrap();
            assert!(index.report().diagnostics.is_empty());
            let state=HudState::default();
            let images=BTreeMap::new();
            let hits=index.rendered(&state,&images);
            let Hit::Node(center)=hits.hit_layout_box(240,240) else{panic!()};
            assert_eq!(center.node.id,"behind");
            let Hit::Node(top)=hits.hit_layout_box(240,45) else{panic!()};
            assert_eq!(top.node.id,if attr.is_empty(){"dial"}else{"behind"});
        }
    }

    #[test]
    fn bottom_anchor_pixel_hits_and_layout_bounds_match_rendered_ink() {
        for size in [24, 36, 44] {
            let source = format!(r##"{{"version":1,"background":"#000000","mask":"none","nodes":[
                {{"id":"bottom","type":"text","text":"A中\nHello","font":"metric","x":80,"y":180,"anchor":"bottom","size":{size},"color":"#ffffff"}}
            ]}}"##);
            let index = EditorHitIndex::parse(&source).unwrap();
            assert!(index.report().diagnostics.is_empty());
            let state = HudState::default();
            let images = BTreeMap::new();
            let hits = index.rendered(&state, &images);
            let node = &index.report().config.nodes[0];
            let bounds = hits.layout_bounds(node, [80.0, 180.0]).unwrap();
            assert_eq!(bounds.y + bounds.height, 180);
            let frame = ConfigRenderer::from_editor(index.report().config.clone(), "", &images).render(&state);
            let coverage = hits.coverage_for_path("$.nodes[0]", &[]).unwrap();
            assert_eq!(coverage.bounds.y + coverage.bounds.height, 180);
            assert_eq!(coverage.bounds.y, bounds.y);
            assert_eq!(coverage.bounds.height, bounds.height);
            for (x, y, pixel) in frame.enumerate_pixels() {
                let painted = pixel.0[0] != 0;
                assert_eq!(matches!(hits.hit_test(x as i32, y as i32), Hit::Node(_)), painted,
                    "size={size}, pixel=({x},{y})");
            }
        }
    }

    #[test]
    fn video_layout_box_is_hittable_without_decoded_frames() {
        let index = EditorHitIndex::parse(r#"{"version":1,"nodes":[{"id":"v","type":"video","path":"clip.mp4","x":20,"y":30,"width":40,"height":25,"fit":"contain"}]}"#).unwrap();
        let videos = BTreeMap::new();
        let images = BTreeMap::new();
        let hits = index.rendered_with_videos(&HudState::default(), &images, &videos);
        assert!(matches!(hits.hit_layout_box(20, 30), Hit::Node(hit) if hit.node.id == "v"));
        assert!(matches!(hits.hit_layout_box(59, 54), Hit::Node(hit) if hit.node.id == "v"));
        assert!(matches!(hits.hit_layout_box(60, 54), Hit::Background { .. }));
        let coverage = hits.coverage_for_path("$.nodes[0]", &[]).unwrap();
        assert_eq!(coverage.bounds, PixelBounds { x: 20, y: 30, width: 40, height: 25 });
        assert!(!coverage.runs.is_empty());
    }

    #[test]
    fn text_and_bound_progress_agree_with_renderer_samples() {
        let index = EditorHitIndex::parse(r##"{"version":1,"nodes":[
            {"id":"text","type":"text","text":"A Z","x":3,"y":1,"size":16,"width":60,"align":"right","font":"latin"},
            {"id":"progress","type":"progress","data":"cpu.load","x":70,"y":1,"width":12,"height":4,"color":"#ffffff"}
        ]}"##).unwrap();
        let state = HudState {
            cpu_load: Some(50.0),
            ..HudState::default()
        };
        let images = BTreeMap::new();
        let preview = index.rendered(&state, &images);
        let renderer = ConfigRenderer::new(index.report().config.clone(), "");
        assert!(renderer.diagnostics().is_empty());
        let frame = renderer.render(&state);
        assert!((0..68).any(|x| (0..22).any(|y| frame.get_pixel(x, y).0[0] > 0)));
        assert!(matches!(preview.hit_test(75, 2), Hit::Node(hit) if hit.node.id == "progress"));
        assert!(matches!(preview.hit_test(76, 2), Hit::Background { .. }));
        let text = preview.coverage_for_path("$.nodes[0]", &[]).unwrap();
        for (x, y, pixel) in frame.enumerate_pixels().filter(|(x, _, _)| *x < 68) {
            assert_eq!(
                text.runs
                    .iter()
                    .any(|run| run.y == y && (run.x_start..run.x_end).contains(&x)),
                pixel.0[0] != 0,
                "glyph pixel ({x}, {y})"
            );
        }
        assert_eq!(
            preview
                .coverage_for_path("$.nodes[1]", &[])
                .unwrap()
                .bounds
                .width,
            6
        );
        let later = index.rendered(
            &HudState {
                cpu_load: Some(25.0),
                ..HudState::default()
            },
            &images,
        );
        assert_eq!(
            later
                .coverage_for_path("$.nodes[1]", &[])
                .unwrap()
                .bounds
                .width,
            3
        );
        for y in 0..22 {
            for x in 0..84 {
                assert_eq!(
                    matches!(preview.hit_test(x, y), Hit::Node(_)),
                    frame.get_pixel(x as u32, y as u32).0[0] != 0,
                    "pixel ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn picking_and_coverage_reuse_localized_ink() {
        let index = EditorHitIndex::parse(r##"{"version":1,"nodes":[
            {"id":"progress","type":"progress","data":"cpu.load","x":70,"y":20,"width":12,"height":4,"color":"#ffffff"},
            {"id":"text","type":"text","text":"A Z","x":200,"y":80,"size":16,"width":60,"align":"right","font":"latin"}
        ]}"##).unwrap();
        let state = HudState {
            cpu_load: Some(50.0),
            ..HudState::default()
        };
        let images = BTreeMap::new();
        let preview = index.rendered(&state, &images);
        assert!(preview.hit_test(2, 2).node().is_none());
        assert!(preview.dynamic.borrow().is_empty());
        let hit = preview.hit_test(74, 21);
        assert_eq!(preview.dynamic.borrow().len(), 1);
        let coverage = preview.coverage(hit.node().unwrap()).unwrap();
        assert_eq!(
            coverage.bounds,
            PixelBounds {
                x: 70,
                y: 20,
                width: 6,
                height: 4
            }
        );
        assert_eq!(preview.dynamic.borrow().len(), 1);
        assert_eq!(
            preview.dynamic.borrow().values().next().unwrap().area,
            Some([70, 20, 76, 24])
        );
    }

    #[test]
    fn static_primitives_agree_with_renderer_samples() {
        use crate::config_render::ConfigRenderer;
        use crate::hud::HudState;
        let index = EditorHitIndex::parse(r##"{
            "version":1,"nodes":[
                {"id":"poly","type":"polygon","x":1.5,"y":1,"points":[[0,0],[12,0],[12,3],[3,3],[3,12],[0,12]],"color":"#ffffff"},
                {"id":"line","type":"line","x":16,"y":4,"x2":6,"y2":8,"width":2,"color":"#ffffff"},
                {"id":"arrow","type":"arrow","x":24,"y":1,"width":15,"height":10,"direction":"up","color":"#ffffff"},
                {"id":"dot","type":"icon","x":42,"y":1,"size":9,"name":"dot","color":"#ffffff"},
                {"id":"check","type":"icon","x":54,"y":1,"size":9,"name":"check","color":"#ffffff"},
                {"id":"p","type":"progress","x":66,"y":1,"width":14,"height":10,"value":50,"radius":3,"direction":"left","color":"#ffffff"}
            ]
        }"##).unwrap();
        let renderer = ConfigRenderer::new(index.report().config.clone(), "layout.jsonc");
        assert!(renderer.diagnostics().is_empty());
        let frame = renderer.render(&HudState::default());
        let images = BTreeMap::new();
        let preview = index.rendered(&HudState::default(), &images);
        for y in 0..16 {
            for x in 0..84 {
                assert_eq!(
                    matches!(preview.hit_test(x, y), Hit::Node(_)),
                    frame.get_pixel(x as u32, y as u32).0 != [0, 0, 0],
                    "pixel ({x}, {y})",
                );
            }
        }
    }
}
