//! Render validated layout nodes on the native RGB canvas.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fontdue::{Font, FontSettings};
use image::{
    DynamicImage, ImageDecoder, Limits, Rgb, RgbImage, RgbaImage, codecs::png::PngDecoder,
};

use crate::config::{Align, CircleMask, Color, Config, Diagnostic, Direction, Fit, Node, NodeKind};
use crate::fonts::{FontFace, Fonts};
use crate::video::VideoFrameSource;
use crate::hud::{HEIGHT, HudState, WIDTH};

const MAX_IMAGE_FILE: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 4096;
const MAX_IMAGE_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_IMAGE_CACHE: u64 = 64 * 1024 * 1024;
const MAX_FONT_FILE: u64 = 16 * 1024 * 1024;
const MAX_FONT_SIZE: f32 = 480.0;

type Asset<T> = Result<Arc<T>, Arc<str>>;

pub struct ConfigRenderer {
    background: Color,
    mask: Option<CircleMask>,
    background_media: Option<Layer>,
    background_view: crate::config::BackgroundView,
    layers: Vec<Layer>,
    fonts: Option<Fonts>,
    diagnostics: Vec<Diagnostic>,
}

struct Layer {
    origin: [f32; 2],
    kind: NodeKind,
    asset: LayerAsset,
}

enum LayerAsset {
    None,
    Image(Arc<RgbaImage>),
    Video(Arc<VideoFrameSource>),
    Font(Arc<Font>),
}

struct Loader<'a> {
    source: &'a Path,
    resources: Resources<'a>,
    images: HashMap<PathBuf, Asset<RgbaImage>>,
    videos: HashMap<(PathBuf, crate::video::Framing), Asset<VideoFrameSource>>,
    image_bytes: u64,
}

enum Resources<'a> {
    Disk {
        root: &'a Path,
        fonts: HashMap<PathBuf, Asset<Font>>,
        videos: HashMap<(PathBuf, crate::video::Framing), Asset<VideoFrameSource>>,
    },
    Editor { images: &'a BTreeMap<PathBuf, RgbaImage>, videos: &'a crate::video::FrameSources },
}

static EMPTY_VIDEOS: std::sync::OnceLock<crate::video::FrameSources> = std::sync::OnceLock::new();

impl ConfigRenderer {
    /// Validate render-time resources and cache both load successes and failures.
    /// `config_path` is the document path, not its containing directory.
    pub fn new(config: Config, config_path: impl AsRef<Path>) -> Self {
        Self::from_disk(config, config_path.as_ref(), &crate::project_root::resource_root())
    }

    fn from_disk(config: Config, config_path: &Path, root: &Path) -> Self {
        Self::with_resources(
            config,
            config_path,
            Resources::Disk { root, fonts: HashMap::new(), videos: HashMap::new() },
        )
    }

    /// Prepare an editor preview from already decoded, approved images.
    /// Keys are the relative `path` values from validated image nodes, as in
    /// `EditorHitIndex::rendered`. `source` labels diagnostics only. Font names
    /// select built-in faces, and missing resources skip the affected node.
    pub fn from_editor(
        config: Config,
        source: impl AsRef<Path>,
        images: &BTreeMap<PathBuf, RgbaImage>,
    ) -> Self {
        Self::from_editor_with_videos(config, source, images, EMPTY_VIDEOS.get_or_init(BTreeMap::new))
    }

    pub fn from_editor_with_videos(
        config: Config,
        source: impl AsRef<Path>,
        images: &BTreeMap<PathBuf, RgbaImage>,
        videos: &crate::video::FrameSources,
    ) -> Self {
        Self::with_resources(config, source.as_ref(), Resources::Editor { images, videos })
    }

    pub fn editor_text_bounds(node: &Node, origin: [f32; 2], state: &HudState) -> Option<[f64; 4]> {
        if !matches!(&node.kind, NodeKind::Text { .. }) { return None; }
        // Use the same built-in font and glyph positioning as the editor renderer.
        static FONTS: std::sync::OnceLock<Fonts> = std::sync::OnceLock::new();
        Layer { origin, kind: node.kind.clone(), asset: LayerAsset::None }
            .text_layout(None, state, FONTS.get_or_init(Fonts::load))
    }

    /// Manipulation box for text: the configured box when present, otherwise
    /// the rendered advance bounds anchored at the node's configured origin.
    pub fn editor_text_layout_bounds(
        node: &Node,
        origin: [f32; 2],
        state: &HudState,
    ) -> Option<[f64; 4]> {
        let NodeKind::Text { width, anchor, .. } = &node.kind else { return None; };
        let ink = Self::editor_text_bounds(node, origin, state)?;
        if *anchor == crate::config::TextAnchor::Bottom {
            let natural_width = (ink[0] + ink[2] - f64::from(origin[0])).max(0.0);
            let width = width.map_or(natural_width, f64::from);
            return Some([
                f64::from(origin[0]),
                ink[1],
                width,
                (f64::from(origin[1]) - ink[1]).max(0.0),
            ]);
        }
        let natural_width = (ink[0] + ink[2] - f64::from(origin[0])).max(0.0);
        let width = width.map_or(natural_width, f64::from);
        Some([
            f64::from(origin[0]),
            ink[1],
            width,
            ink[3],
        ])
    }

    fn with_resources(config: Config, source: &Path, resources: Resources<'_>) -> Self {
        let mut renderer = Self {
            background: config.background,
            mask: config.mask,
            background_media: None,
            background_view: config.background_view,
            layers: Vec::new(),
            fonts: None,
            diagnostics: Vec::new(),
        };
        let mut loader = Loader {
            source,
            resources,
            images: HashMap::new(),
            videos: HashMap::new(),
            image_bytes: 0,
        };
        if let Some(background) = config.background_media {
            renderer.prepare(vec![background], [0.0, 0.0], &mut loader, crate::video::Framing::Background(config.background_view));
            renderer.background_media = renderer.layers.pop();
        }
        renderer.prepare(config.nodes, [0.0, 0.0], &mut loader, crate::video::Framing::Layer);
        renderer
    }

    /// Resolve the files read by this renderer, including missing assets.
    /// Keep the original paths so a watcher can detect symlink retargeting.
    pub fn asset_paths(
        config: &Config,
        config_path: impl AsRef<Path>,
    ) -> std::collections::BTreeSet<PathBuf> {
        fn visit(nodes: &[Node], source: &Path, paths: &mut std::collections::BTreeSet<PathBuf>) {
            for node in nodes {
                match &node.kind {
                    NodeKind::Group { children } | NodeKind::Fragment { children, .. } => {
                        visit(children, source, paths)
                    }
                    NodeKind::Image { path, .. } | NodeKind::Video { path, .. } => {
                        paths.insert(image_path(source, path));
                    }
                    NodeKind::Text {
                        font: Some(name),
                        size,
                        ..
                    } if (0.0 < *size && *size <= MAX_FONT_SIZE)
                        && Fonts::load().by_name(name).is_none() =>
                    {
                        paths.insert(font_path(&crate::project_root::resource_root(), name));
                    }
                    _ => {}
                }
            }
        }
        let mut paths = std::collections::BTreeSet::new();
        visit(config.background_media.as_slice(), config_path.as_ref(), &mut paths);
        visit(&config.nodes, config_path.as_ref(), &mut paths);
        paths
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    #[cfg(test)]
    pub(crate) fn video_sources(&self) -> Vec<Arc<VideoFrameSource>> {
        self.background_media.iter().chain(&self.layers).filter_map(|layer| match &layer.asset {
            LayerAsset::Video(video) => Some(Arc::clone(video)),
            _ => None,
        }).collect()
    }

    /// Number of paintable leaf nodes, including images and bound text with fallbacks.
    pub fn usable_node_count(&self) -> usize {
        self.layers.len() + usize::from(self.background_media.is_some())
    }

    pub fn render(&self, state: &HudState) -> RgbImage {
        self.render_timed(state, std::time::Instant::now())
    }

    pub fn render_timed(&self, state: &HudState, _at: std::time::Instant) -> RgbImage {
        let mut canvas = RgbImage::new(WIDTH, HEIGHT);
        self.render_into(state, &mut canvas);
        canvas
    }

    #[cfg(feature = "sensor-review")]
    pub(crate) fn needs_lhm(&self) -> bool {
        self.layers.iter().any(|layer| bindings(&layer.kind).into_iter().any(|key| {
            canonical_sensor_key(key).is_some()
                || crate::telemetry::expanded_sensor_id(key.strip_prefix("data.").unwrap_or(key)).is_some()
                || matches!(key.strip_prefix("data.").unwrap_or(key), "online" | "sys.online")
        }))
    }

    pub(crate) fn has_video(&self) -> bool {
        self.background_media.iter().chain(&self.layers).any(|layer| matches!(&layer.asset, LayerAsset::Video(_)))
    }

    pub(crate) fn render_into(&self, state: &HudState, canvas: &mut RgbImage) {
        debug_assert_eq!(canvas.dimensions(), (WIDTH, HEIGHT));
        let mut background = Rgb([0, 0, 0]);
        blend(&mut background, self.background.0, 255);
        for pixel in canvas.pixels_mut() { *pixel = background; }
        if let Some(backdrop) = &self.background_media {
            match &backdrop.asset {
                LayerAsset::Image(image) if self.background_view != Default::default() => {
                    paint_background_view(canvas, image, self.background_view);
                }
                _ => backdrop.paint(canvas, state, None),
            }
            let clipped = |x:u32,y:u32, mask:CircleMask| {
                let dx = x as f32 + 0.5 - mask.x;
                let dy = y as f32 + 0.5 - mask.y;
                dx * dx + dy * dy > mask.radius * mask.radius
            };
            // Only retain the ring that belongs to the backdrop and not the
            // foreground. This avoids repainting/resizing the entire media
            // twice and leaves the legacy renderer unchanged without media.
            let physical = CircleMask { x: WIDTH as f32 / 2.0, y: HEIGHT as f32 / 2.0, radius: WIDTH.min(HEIGHT) as f32 / 2.0, color: Color([0,0,0,255]) };
            let safety = self.mask;
            let margin: Vec<_> = match safety {
                Some(mask) if !self.layers.is_empty() => canvas.enumerate_pixels()
                    .filter(|(x,y,_)| !clipped(*x,*y,physical) && clipped(*x,*y,mask))
                    .map(|(_,_,p)| *p).collect(),
                _ => Vec::new(),
            };
            for layer in &self.layers { layer.paint(canvas, state, self.fonts.as_ref()); }
            let mut margin = margin.into_iter();
            for (x,y,pixel) in canvas.enumerate_pixels_mut() {
                if clipped(x,y,physical) { *pixel = Rgb([0,0,0]); }
                else if safety.is_some_and(|mask| clipped(x,y,mask)) &&
                    let Some(backdrop_pixel) = margin.next() { *pixel = backdrop_pixel; }
            }
            return;
        }
        for layer in &self.layers {
            layer.paint(canvas, state, self.fonts.as_ref());
        }
        if let Some(mask) = self.mask {
            let radius_squared = mask.radius * mask.radius;
            for (x, y, pixel) in canvas.enumerate_pixels_mut() {
                let dx = x as f32 + 0.5 - mask.x;
                let dy = y as f32 + 0.5 - mask.y;
                if dx * dx + dy * dy > radius_squared {
                    blend(pixel, mask.color.0, 255);
                }
            }
        }
    }

    fn prepare(&mut self, nodes: Vec<Node>, parent: [f32; 2], loader: &mut Loader<'_>, framing: crate::video::Framing) {
        for node in nodes {
            if node.hidden { continue; }
            let origin = [parent[0] + node.x, parent[1] + node.y];
            let mut diagnostic = |field: &str, message: String| {
                self.diagnostics.push(Diagnostic {
                    source: Some(loader.source.to_owned()),
                    path: format!("{}.{field}", node.source_path),
                    message: format!("node `{}`: {message}", node.id),
                    line: None,
                    column: None,
                });
            };
            let asset = match node.kind {
                NodeKind::Group { children } | NodeKind::Fragment { children, .. } => {
                    self.prepare(children, origin, loader, framing);
                    continue;
                }
                NodeKind::Image { ref path, .. } => match loader.image(path) {
                    Ok(image) => LayerAsset::Image(image),
                    Err(error) => { diagnostic("path", error.to_string()); continue; }
                },
                NodeKind::Video { ref path, .. } => match loader.video(path, framing) {
                    Ok(video) => LayerAsset::Video(video),
                    Err(error) => { diagnostic("path", error.to_string()); continue; }
                },
                NodeKind::Progress {
                    data: Some(ref key),
                    ..
                } if !matches!(
                    reading(&HudState::default(), key),
                    Some(Reading::Number(..))
                ) =>
                {
                    diagnostic(
                        "data",
                        format!("expected a numeric HUD binding, got `{key}`"),
                    );
                    continue;
                }
                NodeKind::Progress { gauge: Some(ref spec), .. } if spec.labels>0 => {
                    self.fonts.get_or_insert_with(Fonts::load);
                    LayerAsset::None
                }
                NodeKind::Text {
                    ref font,
                    ref data,
                    ref text,
                    size,
                    ..
                } => {
                    let empty_state = HudState::default();
                    let mut template = Template::new(text);
                    if let Some(key) = template.by_ref().find_map(|part| match part {
                        TextPart::Binding(key) if reading(&empty_state, key).is_none() => Some(key),
                        _ => None,
                    }) {
                        diagnostic("text", format!("unknown HUD binding `{key}`"));
                        continue;
                    }
                    if let Some(key) = data
                        .as_deref()
                        .filter(|key| reading(&empty_state, key).is_none())
                    {
                        diagnostic("data", format!("unknown HUD binding `{key}`"));
                        continue;
                    }
                    if !(0.0 < size && size <= MAX_FONT_SIZE) {
                        diagnostic(
                            "size",
                            format!("font size must be at most {MAX_FONT_SIZE}px"),
                        );
                        continue;
                    }
                    let fonts = self.fonts.get_or_insert_with(Fonts::load);
                    match font.as_deref() {
                        None => LayerAsset::None,
                        Some(name) if fonts.by_name(name).is_some() => LayerAsset::None,
                        Some(name) => match loader.font(name) {
                            Ok(font) => LayerAsset::Font(font),
                            Err(error) => {
                                diagnostic("font", error.to_string());
                                continue;
                            }
                        },
                    }
                }
                NodeKind::Icon { ref name, .. } if !known_icon(name) => {
                    diagnostic("name", format!("unknown built-in icon `{name}`"));
                    continue;
                }
                _ => LayerAsset::None,
            };
            self.layers.push(Layer {
                origin,
                kind: node.kind,
                asset,
            });
        }
    }
}

fn image_path(source: &Path, relative: &Path) -> PathBuf {
    let relative = relative.to_string_lossy().replace('\\', "/");
    source
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(relative)
}

fn font_path(root: &Path, name: &str) -> PathBuf {
    root
        .join("assets/fonts/open")
        .join(name)
}

impl Loader<'_> {
    fn image(&mut self, relative: &Path) -> Asset<RgbaImage> {
        let path = match self.resources {
            Resources::Disk { .. } => {
                let path = image_path(self.source, relative);
                path.canonicalize().unwrap_or(path)
            }
            Resources::Editor { .. } => relative.to_owned(),
        };
        self.images
            .entry(path.clone())
            .or_insert_with(|| {
                let remaining = MAX_IMAGE_CACHE - self.image_bytes;
                let image = match self.resources {
                    Resources::Disk { .. } => load_png(&path, remaining).map_err(|error| {
                        Arc::<str>::from(format!("cannot load PNG `{}`: {error}", path.display()))
                    })?,
                    Resources::Editor { images, .. } => editor_image(images, &path, remaining)?,
                };
                self.image_bytes += image.as_raw().len() as u64;
                Ok(Arc::new(image))
            })
            .clone()
    }

    fn video(&mut self, relative: &Path, framing: crate::video::Framing) -> Result<Arc<VideoFrameSource>, Arc<str>> {
        let full = self.source.parent().unwrap_or_else(|| Path::new(".")).join(relative);
        let Resources::Disk { videos, .. } = &mut self.resources else {
            if let Resources::Editor { videos, .. } = &self.resources {
                return videos.get(&(relative.to_owned(),framing)).cloned().ok_or_else(|| Arc::<str>::from(format!("video `{}` was not supplied", relative.display())));
            }
            unreachable!()
        };
        let key = full.canonicalize().unwrap_or(full);
        videos.entry((key.clone(),framing)).or_insert_with(|| {
            let load = || -> Result<Arc<VideoFrameSource>, String> {
                let metadata = std::fs::symlink_metadata(&key).map_err(|e| e.to_string())?;
                if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > crate::video::MAX_MP4_BYTES as u64 {
                    return Err("MP4 must be a regular local file no larger than 32 MiB".into());
                }
                let bytes = read_asset(&key, crate::video::MAX_MP4_BYTES as u64).map_err(|e| e.to_string())?;
                VideoFrameSource::open_framed(&bytes, crate::config::ffmpeg_path, framing).map(Arc::new).map_err(|e| e.to_string())
            };
            load().map_err(Arc::<str>::from)
        }).clone()
    }
    fn font(&mut self, name: &str) -> Asset<Font> {
        let Resources::Disk { root, fonts, .. } = &mut self.resources else {
            return Err(format!("unknown built-in font `{name}`").into());
        };
        let path = font_path(root, name);
        fonts
            .entry(path.clone())
            .or_insert_with(|| {
                let load = || {
                    let bytes = read_asset(&path, MAX_FONT_FILE)?;
                    let settings = FontSettings {
                        load_substitutions: false,
                        ..FontSettings::default()
                    };
                    Font::from_bytes_lazy(bytes, settings).map_err(str::to_owned)
                };
                load().map(Arc::new).map_err(|error| {
                    Arc::<str>::from(format!("cannot load font `{}`: {error}", path.display()))
                })
            })
            .clone()
    }
}

fn editor_image(
    images: &BTreeMap<PathBuf, RgbaImage>,
    path: &Path,
    remaining: u64,
) -> Result<RgbaImage, Arc<str>> {
    if path.as_os_str().is_empty()
        || path.has_root()
        || matches!(path.components().next(), Some(std::path::Component::Prefix(_)))
    {
        return Err(format!("expected a relative editor image path `{}`", path.display()).into());
    }
    let image = images.get(path).ok_or_else(|| {
        Arc::<str>::from(format!("editor image `{}` was not supplied", path.display()))
    })?;
    let (width, height) = image.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_IMAGE_EDGE
        || height > MAX_IMAGE_EDGE
        || pixels > MAX_IMAGE_PIXELS
    {
        return Err(format!(
            "editor image `{}` must fit {MAX_IMAGE_EDGE}px per edge and {MAX_IMAGE_PIXELS} pixels",
            path.display()
        ).into());
    }
    if image.as_raw().len() as u64 > remaining {
        return Err(format!("editor image `{}` exceeds the {MAX_IMAGE_CACHE}-byte RGBA cache", path.display()).into());
    }
    Ok(image.clone())
}

fn read_asset(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let metadata = file.metadata().map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("expected a regular file".to_owned());
    }
    if metadata.len() > limit {
        return Err(format!("file exceeds {limit} bytes"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("file exceeds {limit} bytes"));
    }
    Ok(bytes)
}

fn load_png(path: &Path, remaining: u64) -> Result<RgbaImage, String> {
    let bytes = read_asset(path, MAX_IMAGE_FILE)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(MAX_IMAGE_CACHE);
    let decoder =
        PngDecoder::with_limits(Cursor::new(bytes), limits).map_err(|err| err.to_string())?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_IMAGE_PIXELS || decoder.total_bytes() > MAX_IMAGE_CACHE {
        return Err(format!(
            "image exceeds {MAX_IMAGE_PIXELS} pixels or {MAX_IMAGE_CACHE} decoded bytes"
        ));
    }
    if pixels * 4 > remaining {
        return Err(format!("RGBA cache exceeds {MAX_IMAGE_CACHE} bytes"));
    }
    DynamicImage::from_decoder(decoder)
        .map(DynamicImage::into_rgba8)
        .map_err(|err| err.to_string())
}

impl Layer {
    fn text_layout(&self, canvas: Option<&mut RgbImage>, state: &HudState, fonts: &Fonts) -> Option<[f64; 4]> {
        let NodeKind::Text {
                text,
                data,
                unit,
                fallback,
                size,
                width,
                color,
                font,
                align,
                anchor,
                precision,
                labels,
            } = &self.kind else { return None; };
                let rendered = format_text(
                    text,
                    data.as_deref(),
                    unit.as_deref(),
                    fallback.as_deref().unwrap_or("N/A"),
                    *precision,
                    labels,
                    state,
                );
                if rendered.is_empty() || *size <= 0.0 {
                    return None;
                }
                let default = &fonts.label_cn;
                let face = font
                    .as_deref()
                    .and_then(|name| fonts.by_name(name))
                    .unwrap_or(default);
                let preferred = match &self.asset {
                    LayerAsset::Font(font) => font.as_ref(),
                    _ => face.font(),
                };
                let mut origin = self.origin;
                if *anchor == crate::config::TextAnchor::Bottom {
                    let bounds = paint_text(
                        None, &rendered, origin, *size, *width, *align, *color, preferred, default,
                    )?;
                    origin[1] -= (bounds[1] + bounds[3] - f64::from(self.origin[1])) as f32;
                }
                paint_text(
                    canvas,
                    &rendered,
                    origin,
                    *size,
                    *width,
                    *align,
                    *color,
                    preferred,
                    default,
                )
    }

    fn paint(&self, canvas: &mut RgbImage, state: &HudState, fonts: Option<&Fonts>) {
        let [x, y] = self.origin;
        match &self.kind {
            NodeKind::Text { .. } => {
                self.text_layout(Some(canvas), state, fonts.expect("prepared text has font faces"));
            }
            NodeKind::Rect {
                width,
                height,
                color,
            } => rectangle(canvas, [x, y, *width, *height], 0.0, *color),
            NodeKind::Polygon { points, color } => {
                let points: Vec<_> = points.iter().map(|p| [x + p[0], y + p[1]]).collect();
                polygon(canvas, &points, *color);
            }
            NodeKind::Image { width, height, fit, .. } => {
                if let LayerAsset::Image(image) = &self.asset { paint_image(canvas, [x, y, *width, *height], image, *fit); }
            }
            NodeKind::Video { width, height, fit, .. } => {
                if let LayerAsset::Video(video) = &self.asset {
                    if let Some(frame) = video.frame() { paint_image(canvas, [x, y, *width, *height], frame.as_ref(), *fit); }
                    else if let Some(error) = video.error() { /* decode error remains isolated to this layer */ let _ = error; }
                }
            }
            NodeKind::Progress {
                gauge,
                width,
                height,
                value,
                data,
                min,
                max,
                color,
                background,
                fallback,
                radius,
                direction,
            } => {
                let bounds = [x, y, *width, *height];

                let bound = data.as_deref().and_then(|key| match reading(state, key) {
                    Some(Reading::Number(value, _)) => value,
                    _ => None,
                });
                let current = bound.or(value.map(f64::from)).or(fallback.map(f64::from));
                if let Some(spec) = gauge {
                    let fraction = current.map(|v| ((v - f64::from(*min)) / (f64::from(*max) - f64::from(*min))).clamp(0.,1.) as f32).unwrap_or(0.);
                    let active = if current.is_some_and(|v|v>=f64::from(spec.warning)) { spec.alert } else { *color };
                    let sample = |u:f32| gauge_color(spec,*color,*min,*max,u,active);
                    paint_gauge(canvas, bounds, spec, fraction, &sample, *background);
                    if spec.labels>0 && spec.style!="bars" {
                        if let Some(fonts)=fonts {
                            let radius=width.min(*height)*0.5;
                            let size=(radius*0.092).clamp(9.,18.);
                            let inset=radius-spec.thickness*1.65-size*1.65;
                            if inset>size {
                                for i in 0..=spec.labels {
                                    if i==spec.labels && spec.end-spec.start>=359.9 {continue;}
                                    let u=i as f32/spec.labels as f32;
                                    let (s,c)=(spec.start+(spec.end-spec.start)*u).to_radians().sin_cos();
                                    let origin=[x+width*0.5+s*inset-size*2.,y+height*0.5-c*inset-size*0.6];
                                    let label=format!("{:.0}",min+(max-min)*u);
                                    paint_text(Some(canvas),&label,origin,size,Some(size*4.),Align::Center,
                                        sample(u),fonts.metric.font(),&fonts.label_cn);
                                }
                            }
                        }
                    }
                    return;
                }
                if let Some(track) = background {
                    rectangle(canvas, bounds, *radius, *track);
                }
                if let Some(value) = current {
                    let fraction = ((value - f64::from(*min))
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
                    rectangle(canvas, filled, *radius, *color);
                }
            }
            NodeKind::Line {
                x2,
                y2,
                width,
                color,
            } => line(canvas, self.origin, [x + x2, y + y2], *width, *color),
            NodeKind::Arrow {
                direction,
                width,
                height,
                color,
            } => arrow(canvas, [x, y, *width, *height], *direction, *color),
            NodeKind::Icon { name, size, color } => icon(canvas, self.origin, *size, name, *color),
            NodeKind::Group { .. } | NodeKind::Fragment { .. } => {
                unreachable!("containers are flattened")
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Reading {
    Number(Option<f64>, &'static str),
    Bool(bool),
}

fn canonical_sensor_key(key: &str) -> Option<&'static str> {
    let key = key.strip_prefix("data.").unwrap_or(key);
    Some(match key {
        "cpu_temp" | "cpu.temp" => "cpu_temp",
        "cpu_load" | "cpu.load" => "cpu_load",
        "cpu_power" | "cpu.power" => "cpu_power",
        "gpu_temp" | "gpu.temp" => "gpu_temp",
        "gpu_load" | "gpu.load" => "gpu_load",
        "gpu_power" | "gpu.power" => "gpu_power",
        "gpu_fan_rpm" | "gpu.fan_rpm" | "gpu.fan.rpm" => "gpu_fan_rpm",
        "cpu_fan_rpm" | "cpu.fan_rpm" | "cpu.fan.rpm" => "cpu_fan_rpm",
        "sys_fan_rpm" | "sys.fan_rpm" | "sys.fan.rpm" => "sys_fan_rpm",
        "pump_rpm" | "pump.rpm" => "pump_rpm",
        "mb_temp" | "mb.temp" => "mb_temp",
        "gpu_mem_used_mb" | "gpu.mem_used_mb" | "gpu.mem.used_mb" => "gpu_mem_used_mb",
        "gpu_mem_total_mb" | "gpu.mem_total_mb" | "gpu.mem.total_mb" => "gpu_mem_total_mb",
        "mem_percent" | "mem.percent" => "mem_percent",
        "mem_used_mb" | "mem.used_mb" => "mem_used_mb",
        "mem_total_mb" | "mem.total_mb" => "mem_total_mb",
        _ => return None,
    })
}

fn reading(state: &HudState, key: &str) -> Option<Reading> {
    let bare = key.strip_prefix("data.").unwrap_or(key);
    if matches!(bare, "online" | "sys.online") { return Some(Reading::Bool(state.online)); }
    if let Some(_id) = crate::telemetry::expanded_sensor_id(bare) {
        #[cfg(feature = "sensor-review")]
        if let Some(row) = state.catalog.as_ref().and_then(|c| c.sensors.get(_id))
            && let Some(unit) = row.kind.unit()
        {
            return Some(Reading::Number(row.value, unit));
        }
        // Renderer validation is done before there are values (and on other profiles).
        // Recognize the key while still rendering its configured N/A fallback.
        return Some(Reading::Number(None, ""));
    }
    let (value, unit) = match canonical_sensor_key(key)? {
        "cpu_temp" => (state.cpu_temp, "°C"),
        "cpu_load" => (state.cpu_load, "%"),
        "cpu_power" => (state.cpu_power, " W"),
        "gpu_temp" => (state.gpu_temp, "°C"),
        "gpu_load" => (state.gpu_load, "%"),
        "gpu_power" => (state.gpu_power, " W"),
        "gpu_fan_rpm" => (state.gpu_fan_rpm, " RPM"),
        "cpu_fan_rpm" => (state.cpu_fan_rpm, " RPM"),
        "sys_fan_rpm" => (state.sys_fan_rpm, " RPM"),
        "pump_rpm" => (state.pump_rpm, " RPM"),
        "mb_temp" => (state.mb_temp, "°C"),
        "gpu_mem_used_mb" => (state.gpu_mem_used_mb, " MB"),
        "gpu_mem_total_mb" => (state.gpu_mem_total_mb, " MB"),
        "mem_percent" => (state.mem_percent, "%"),
        "mem_used_mb" => (state.mem_used_mb, " MB"),
        "mem_total_mb" => (state.mem_total_mb, " MB"),
        _ => return None,
    };
    Some(Reading::Number(value.filter(|value| value.is_finite()), unit))
}

#[cfg(feature = "sensor-review")]
fn bindings(kind: &NodeKind) -> Vec<&str> {
    match kind {
        NodeKind::Text { text, data, .. } => {
            let used = Template::new(text).filter_map(|part| match part {
                TextPart::Binding(key) => Some(key),
                _ => None,
            }).collect::<Vec<_>>();
            if used.is_empty() { data.iter().map(String::as_str).collect() } else { used }
        }
        NodeKind::Progress { data: Some(key), .. } => vec![key],
        _ => Vec::new(),
    }
}

#[cfg(feature = "sensor-review")]
pub(crate) fn layout_sensor_keys(input: &str) -> Option<Vec<String>> {
    fn collect(nodes: &[crate::config::Node], found: &mut std::collections::BTreeSet<String>) {
        let mut one = |key: &str| {
            if let Some(k) = canonical_sensor_key(key) { found.insert(k.into()); }
            let bare = key.strip_prefix("data.").unwrap_or(key);
            if crate::telemetry::catalog::id_from_binding(bare).is_some() { found.insert(bare.into()); }
        };
        for node in nodes {
            if node.hidden {continue;}
            for key in bindings(&node.kind) { one(key); }
        }
        for node in nodes {
            if node.hidden {continue;}
            if let NodeKind::Group { children } | NodeKind::Fragment { children, .. } = &node.kind {
                collect(children, found);
            }
        }
    }
    let report = crate::config::parse_jsonc(input).ok()?;
    if !report.diagnostics.is_empty() { return None; }
    let mut found = std::collections::BTreeSet::new();
    collect(&report.config.nodes, &mut found);
    Some(found.into_iter().collect())
}


fn format_text(
    text: &str,
    data: Option<&str>,
    unit: Option<&str>,
    fallback: &str,
    precision: u8,
    labels: &BTreeMap<String, String>,
    state: &HudState,
) -> String {
    let format_value = |key| match reading(state, key) {
        Some(Reading::Number(Some(value), default_unit)) => {
            let value = format!("{value:.precision$}", precision = usize::from(precision));
            labels
                .get(&value)
                .cloned()
                .unwrap_or_else(|| value + unit.unwrap_or(default_unit))
        }
        Some(Reading::Bool(value)) => {
            let value = if value { "true" } else { "false" };
            labels
                .get(value)
                .cloned()
                .unwrap_or_else(|| value.to_owned() + unit.unwrap_or(""))
        }
        _ => fallback.to_owned(),
    };
    let mut output = String::new();
    let mut substituted = false;
    for part in Template::new(text) {
        match part {
            TextPart::Literal(literal) => output.push_str(literal),
            TextPart::Binding(key) => {
                output.push_str(&format_value(key));
                substituted = true;
            }
        }
    }
    if let Some(key) = data.filter(|_| !substituted) {
        output.push_str(&format_value(key));
    }
    output
}

enum TextPart<'a> {
    Literal(&'a str),
    Binding(&'a str),
}

struct Template<'a>(&'a str);

impl<'a> Template<'a> {
    fn new(text: &'a str) -> Self {
        Self(text)
    }
}

impl<'a> Iterator for Template<'a> {
    type Item = TextPart<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let text = self.0;
        if text.is_empty() {
            return None;
        }
        let next_brace = text.find(['{', '}']).unwrap_or(text.len());
        if next_brace != 0 {
            self.0 = &text[next_brace..];
            return Some(TextPart::Literal(&text[..next_brace]));
        }
        if text.starts_with("{{") || text.starts_with("}}") {
            self.0 = &text[2..];
        } else if let Some(rest) = text.strip_prefix('{')
            && let Some(end) = rest.find('}').filter(|&end| is_binding_key(&rest[..end]))
        {
            self.0 = &rest[end + 1..];
            return Some(TextPart::Binding(&rest[..end]));
        } else {
            self.0 = &text[1..];
        }
        Some(TextPart::Literal(&text[..1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_jsonc;

    #[test]
    fn binding_formats_precision_units_labels_and_missing_values() {
        let state = HudState {
            cpu_temp: Some(72.25),
            gpu_load: Some(f64::NAN),
            online: true,
            ..HudState::default()
        };
        let labels = BTreeMap::from([("true".to_owned(), "UP".to_owned())]);
        assert_eq!(
            format_text(
                "{data.cpu.temp}/{online}/{gpu.load}",
                None,
                None,
                "-",
                2,
                &labels,
                &state
            ),
            "72.25°C/UP/-"
        );
        assert_eq!(
            format_text("T: ", Some("cpu_temp"), Some(""), "-", 1, &labels, &state),
            "T: 72.2"
        );
    }

    #[test]
    fn mixed_script_text_uses_one_shared_baseline() {
        let fonts = Fonts::load();
        let size = 32.0;
        let origin_y = 88.0;
        let text = "A中";
        let preferred = fonts.metric.font();
        let fallback = &fonts.label_cn;
        let a = preferred.metrics('A', size);
        let cjk = fallback.font().metrics('中', size);
        let mut pixels = RgbImage::new(WIDTH, HEIGHT);
        paint_text(
            Some(&mut pixels), text, [30.0, origin_y], size, None,
            Align::Left, Color([255, 255, 255, 255]), preferred, fallback,
        );
        let first_left = (30.0f32.round() as i32 + a.xmin).max(0) as u32;
        let first_right = (30.0f32.round() as i32 + a.xmin + a.width as i32).max(0) as u32;
        let second_pen = 30.0 + a.advance_width;
        let second_left = (second_pen as i32 + cjk.xmin).max(0) as u32;
        let second_right = (second_pen as i32 + cjk.xmin + cjk.width as i32).max(0) as u32;
        let ink_bottom = |left: u32, right: u32| {
            (0..HEIGHT).rev().find(|&y| {
                (left..right.min(WIDTH)).any(|x| pixels.get_pixel(x, y).0[0] != 0)
            }).expect("glyph pixels")
        };
        let a_bottom = ink_bottom(first_left, first_right) as i32;
        let cjk_bottom = ink_bottom(second_left, second_right) as i32;
        let a_baseline = a_bottom + 1 + a.ymin;
        let cjk_baseline = cjk_bottom + 1 + cjk.ymin;
        let ascent = (a.ymin + a.height as i32).max(cjk.ymin + cjk.height as i32).max(0);
        assert_eq!(a_baseline, cjk_baseline, "mixed-font baseline");
        assert_eq!(a_baseline, origin_y.round() as i32 + ascent);
    }

    #[test]
    fn editor_text_bounds_use_natural_advance_when_width_is_absent() {
        let report = parse_jsonc(r##"{"version":1,"nodes":[
            {"id":"latin","type":"text","text":"Hello","x":20,"y":70,"size":24,"color":"#ffffff","font":"latin"},
            {"id":"mixed","type":"text","text":"A中","x":30,"y":110,"size":32,"color":"#ffffff","font":"metric"},
            {"id":"box","type":"text","text":"Box","x":40,"y":150,"width":120,"size":24,"color":"#ffffff"}
        ]}"##).unwrap();
        let nodes = report.config.nodes;
        let state = HudState::default();
        let latin = ConfigRenderer::editor_text_layout_bounds(&nodes[0], [20.0, 70.0], &state).unwrap();
        let mixed = ConfigRenderer::editor_text_layout_bounds(&nodes[1], [30.0, 110.0], &state).unwrap();
        let explicit = ConfigRenderer::editor_text_layout_bounds(&nodes[2], [40.0, 150.0], &state).unwrap();
        assert!(latin[2] > 0.0 && mixed[2] > latin[2] / 2.0);
        assert_eq!(explicit[2], 120.0);
        assert_eq!(explicit[1], 150.0);
        assert!(matches!(nodes[0].kind, NodeKind::Text { anchor: crate::config::TextAnchor::Top, .. }));
    }

    #[test]
    fn bottom_anchored_mixed_text_keeps_ink_bottom_at_y() {
        let report = parse_jsonc(r##"{"version":1,"mask":"none","background":"#000000","nodes":[
            {"id":"bottom","type":"text","x":32,"y":96,"text":"A中","font":"metric","size":32,"anchor":"bottom","color":"#FFFFFF"}
        ]}"##).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let node = &report.config.nodes[0];
        let state = HudState::default();
        let bounds = ConfigRenderer::editor_text_layout_bounds(node, [32.0,96.0], &state).unwrap();
        assert!(bounds[1] < 96.0);
        assert!(bounds[1] + bounds[3] >= 95.0 && bounds[1] + bounds[3] <= 96.0);
        let renderer = ConfigRenderer::from_editor(report.config, "bottom.jsonc", &BTreeMap::new());
        let frame = renderer.render(&state);
        assert!((0..WIDTH).any(|x| (0..96).any(|y| frame.get_pixel(x,y).0 != [0,0,0])));
        assert!((96..HEIGHT).all(|y| (0..WIDTH).all(|x| frame.get_pixel(x,y).0 == [0,0,0])));
    }

    #[test]
    fn bottom_anchored_texts_of_different_sizes_share_the_same_pixel_bottom() {
        let report = parse_jsonc(r##"{"version":1,"mask":"none","background":"#000000","nodes":[
            {"id":"small","type":"text","x":20,"y":140,"text":"Ag","font":"metric","size":12,"anchor":"bottom","color":"#FFFFFF"},
            {"id":"medium","type":"text","x":120,"y":140,"text":"Ag","font":"metric","size":28,"anchor":"bottom","color":"#FFFFFF"},
            {"id":"large","type":"text","x":260,"y":140,"text":"Ag","font":"metric","size":52,"anchor":"bottom","color":"#FFFFFF"}
        ]}"##).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let state = HudState::default();
        let renderer = ConfigRenderer::from_editor(report.config, "bottoms.jsonc", &BTreeMap::new());
        let frame = renderer.render(&state);
        let bottoms: Vec<u32> = [(0..100), (100..240), (240..420)]
            .into_iter()
            .map(|range| {
                let mut bottom = 0u32;
                for y in 0..HEIGHT {
                    for x in range.clone() {
                        if frame.get_pixel(x, y).0 != [0, 0, 0] {
                            bottom = bottom.max(y);
                        }
                    }
                }
                bottom
            })
            .collect();
        assert_eq!(bottoms[0], bottoms[1], "12px and 28px text bottoms: {bottoms:?}");
        assert_eq!(bottoms[1], bottoms[2], "28px and 52px text bottoms: {bottoms:?}");
        assert!(bottoms.iter().all(|bottom| *bottom < 140));
    }

    #[test]
    fn lowercase_and_uppercase_glyphs_share_one_baseline_in_a_single_font_line() {
        let report = parse_jsonc(r##"{"version":1,"mask":"none","background":"#000000","nodes":[
            {"id":"mixed-case","type":"text","x":20,"y":60,"text":"x H","font":"latin","size":40,"color":"#FFFFFF"}
        ]}"##).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let renderer = ConfigRenderer::from_editor(report.config, "case.jsonc", &BTreeMap::new());
        let frame = renderer.render(&HudState::default());
        let mut columns = Vec::new();
        for x in 0..WIDTH {
            let mut bottom = None;
            for y in 0..HEIGHT {
                if frame.get_pixel(x, y).0 != [0, 0, 0] {
                    bottom = Some(y);
                }
            }
            columns.push(bottom);
        }
        let mut runs = Vec::new();
        let mut start = None;
        for (x, bottom) in columns.iter().enumerate() {
            match (bottom, start) {
                (Some(_), None) => start = Some(x),
                (None, Some(s)) => {
                    runs.push((s, x));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start { runs.push((s, WIDTH as usize)); }
        assert_eq!(runs.len(), 2, "expected separate glyph runs for x and H: {runs:?}");
        let bottoms: Vec<u32> = runs.iter().map(|(a, b)| {
            (0..HEIGHT).rev().find(|&y| (*a..*b).any(|x| frame.get_pixel(x as u32, y).0 != [0, 0, 0])).unwrap()
        }).collect();
        assert_eq!(bottoms[0], bottoms[1], "lowercase x bottom {:?} and uppercase H bottom {:?} must share baseline", bottoms[0], bottoms[1]);
    }

    #[test]
    fn paints_nested_fragment_alpha_and_round_mask() {
        let config = parse_jsonc(r##"{
            "version": 1, "background": "#102030",
            "mask": {"x": 20, "y": 20, "radius": 16, "color": "#000000"},
            "fragments": {"card": [{"id":"body", "type":"rect", "x":2, "y":3, "width":5, "height":6, "color":"#FF000080"}]},
            "nodes": [{"id":"g", "type":"group", "x":10, "y":10, "children":[
                {"id":"card-ref", "type":"fragment", "ref":"card", "x":7, "y":5},
                {"id":"missing", "type":"image", "path":"does-not-exist.png", "width":2, "height":2}
            ]}]
        }"##).unwrap();
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
        let source = Path::new("templates/layout.jsonc");
        assert_eq!(
            ConfigRenderer::asset_paths(&config.config, source),
            std::collections::BTreeSet::from([
                PathBuf::from("templates").join("does-not-exist.png")
            ])
        );
        let renderer = ConfigRenderer::new(config.config, source);
        assert_eq!(renderer.usable_node_count(), 1);
        assert_eq!(
            renderer.diagnostics()[0].path,
            "$.nodes[0].children[1].path"
        );
        let image = renderer.render(&HudState::default());
        assert_eq!(image.get_pixel(19, 18).0, [136, 16, 24]);
        assert_eq!(image.get_pixel(24, 18).0, [16, 32, 48]);
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 0]);
    }

    #[test]
    fn unknown_bindings_are_local_and_keep_source_paths() {
        let config = parse_jsonc(
            r##"{"version":1,"nodes":[
            {"id":"a","type":"text","text":"{cpu.typo}"},
            {"id":"b","type":"text","data":"typo"},
            {"id":"c","type":"progress","data":"online","width":20,"height":2,"color":"#fff000"},
            {"id":"d","type":"text","data":"cpu.temp","fallback":"N/A"}
        ]}"##,
        )
        .unwrap();
        let renderer = ConfigRenderer::new(config.config, "scene.jsonc");
        assert_eq!(renderer.usable_node_count(), 1);
        let paths: Vec<_> = renderer
            .diagnostics()
            .iter()
            .map(|diagnostic| diagnostic.path.as_str())
            .collect();
        assert_eq!(
            paths,
            ["$.nodes[0].text", "$.nodes[1].data", "$.nodes[2].data"]
        );
    }

    #[test]
    fn png_resources_decode_once_and_preserve_alpha() {
        let dir = std::env::temp_dir().join(format!("valkyrie-render-png-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("alpha.png");
        let mut png = RgbaImage::new(2, 1);
        png.put_pixel(0, 0, image::Rgba([255, 0, 0, 128]));
        png.put_pixel(1, 0, image::Rgba([0, 255, 0, 0]));
        png.save(&path).unwrap();
        let config = parse_jsonc(r##"{"version":1, "background":"#0000FF", "nodes":[
            {"id":"fill", "type":"image", "path":"alpha.png", "width":4, "height":4, "fit":"fill"},
            {"id":"center", "type":"image", "path":"alpha.png", "x":10, "width":4, "height":3, "fit":"center"}
        ]}"##).unwrap();
        let renderer = ConfigRenderer::new(config.config, dir.join("scene.jsonc"));
        assert!(
            renderer.diagnostics().is_empty(),
            "{:?}",
            renderer.diagnostics()
        );
        let [first, second] = &renderer.layers[..] else {
            panic!("expected two image layers")
        };
        let (LayerAsset::Image(a), LayerAsset::Image(b)) = (&first.asset, &second.asset) else {
            panic!("expected decoded images")
        };
        assert!(Arc::ptr_eq(a, b));
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        let image = renderer.render(&HudState::default());
        assert_eq!(image.get_pixel(1, 3).0, [128, 0, 127]);
        assert_eq!(image.get_pixel(2, 3).0, [0, 0, 255]);
        assert_eq!(image.get_pixel(11, 1).0, [128, 0, 127]);
        assert_eq!(image.get_pixel(11, 0).0, [0, 0, 255]);
    }

    #[test]
    fn editor_uses_only_supplied_images_and_builtin_font_names() {
        let dir = std::env::temp_dir().join(format!("vh-editor-render-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let fonts = dir.join("assets/fonts/open");
        std::fs::create_dir_all(&fonts).unwrap();
        std::fs::write(fonts.join("JetBrainsMono-Bold.ttf"), include_bytes!("../assets/fonts/open/JetBrainsMono-Bold.ttf")).unwrap();
        let disk_image = dir.join("disk.png");
        let red = RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        red.save(&disk_image).unwrap();
        let report = parse_jsonc(r##"{"version":1,"background":"#0000FF","nodes":[
            {"id":"disk","type":"image","path":"disk.png","width":2,"height":2,"fit":"fill"},
            {"id":"injected","type":"image","path":"images/approved.png","x":3,"width":2,"height":2,"fit":"fill"},
            {"id":"custom","type":"text","font":"JetBrainsMono-Bold.ttf","text":"Custom"},
            {"id":"builtin","type":"text","font":"metric","text":"Built in","x":50}
        ]}"##).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let source = dir.join("layout.jsonc");
        let disk = ConfigRenderer::from_disk(report.config.clone(), &source, &dir);
        assert_eq!(disk.usable_node_count(), 3);
        let renderer = ConfigRenderer::from_editor(
            report.config,
            &source,
            &BTreeMap::from([(PathBuf::from("images/approved.png"), red)]),
        );
        std::fs::remove_file(disk_image).unwrap();
        std::fs::remove_dir_all(dir).unwrap();

        assert_eq!(renderer.usable_node_count(), 2);
        let [missing, unknown_font] = renderer.diagnostics() else {
            panic!("expected image and font diagnostics: {:?}", renderer.diagnostics());
        };
        assert_eq!(missing.source.as_deref(), Some(source.as_path()));
        assert_eq!(missing.path, "$.nodes[0].path");
        assert!(missing.message.contains("was not supplied"));
        assert_eq!(unknown_font.path, "$.nodes[2].font");
        assert!(unknown_font.message.contains("unknown built-in font"));
        let frame = renderer.render(&HudState::default());
        assert_eq!(frame.get_pixel(0, 0).0, [0, 0, 255]);
        assert_eq!(frame.get_pixel(3, 0).0, [255, 0, 0]);
    }

    #[test]
    fn editor_image_cache_checks_limits_and_reuses_layers() {
        let images = BTreeMap::from([
            (PathBuf::from("first.png"), RgbaImage::new(1, 1)),
            (PathBuf::from("second.png"), RgbaImage::new(1, 1)),
            (PathBuf::from("wide.png"), RgbaImage::new(MAX_IMAGE_EDGE + 1, 1)),
            (PathBuf::from("/absolute.png"), RgbaImage::new(1, 1)),
        ]);
        let mut loader = Loader {
            source: Path::new("layout.jsonc"),
            resources: Resources::Editor { images: &images, videos: &BTreeMap::new() },
            images: HashMap::new(),
            videos: HashMap::new(),
            image_bytes: MAX_IMAGE_CACHE - 4,
        };
        assert!(loader.image(Path::new("wide.png")).unwrap_err().contains("per edge"));
        assert!(loader.image(Path::new("/absolute.png")).unwrap_err().contains("relative"));
        let first = loader.image(Path::new("first.png")).unwrap();
        assert_eq!(loader.image_bytes, MAX_IMAGE_CACHE);
        assert!(Arc::ptr_eq(&first, &loader.image(Path::new("first.png")).unwrap()));
        assert!(loader.image(Path::new("second.png")).unwrap_err().contains("RGBA cache"));
    }

    #[test]
    fn user_can_remove_metric_and_replace_title_with_transparent_png() {
        let dir = std::env::temp_dir().join(format!("vh-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("title.png");
        let mut image = image::RgbaImage::from_pixel(2, 1, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, image::Rgba([0, 0, 0, 0]));
        image.save(&png).unwrap();
        let file = dir.join("layout.jsonc");
        let base = r##"{"version":1,"background":"#0000FF","mask":"none","nodes":[{"id":"metric","type":"rect","x":10,"y":10,"width":8,"height":8,"color":"#FFFFFF"},{"id":"title","type":"rect","x":20,"y":10,"width":2,"height":1,"color":"#FFFFFF"}]}"##;
        let edited = r##"{"version":1,"background":"#0000FF","mask":"none","nodes":[{"id":"title","type":"image","x":20,"y":10,"width":2,"height":1,"fit":"fill","path":"title.png"}]}"##;
        let render = |json: &str| {
            let report = crate::config::parse_jsonc(json).unwrap();
            assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
            let renderer = ConfigRenderer::new(report.config, &file);
            assert!(renderer.diagnostics().is_empty(), "{:?}", renderer.diagnostics());
            renderer.render(&HudState::default())
        };
        let old = render(base); let new = render(edited);
        assert_eq!(old.get_pixel(10, 10).0, [255, 255, 255]);
        assert_eq!(new.get_pixel(10, 10).0, [0, 0, 255]);
        assert_eq!(new.get_pixel(20, 10).0, [255, 0, 0]);
        assert_eq!(new.get_pixel(21, 10).0, [0, 0, 255]);
        std::fs::remove_file(png).unwrap(); std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn gauge_palettes_and_ranges(){
        let mut doc=serde_json::json!({"version":1,"nodes":[{
            "type":"progress","id":"test","gauge":"bars","width":200,"height":32,"value":100,
            "x":100,"y":200,"palette":"zones","color":"#00FF00","midColor":"#FFFF00","alertColor":"#FF0000",
            "caution":50,"warning":80,"ticks":10,"thickness":12
        }]});
        let paint=|doc:&serde_json::Value|{
            let report=parse_jsonc(&doc.to_string()).unwrap();
            assert!(report.diagnostics.is_empty(),"{:?}",report.diagnostics);
            ConfigRenderer::from_editor(report.config,"test",&BTreeMap::new()).render(&HudState::default())
        };
        let bars=paint(&doc);
        assert_eq!(bars.get_pixel(105,216).0,[0,255,0]);
        assert_eq!(bars.get_pixel(205,216).0,[255,255,0]);
        assert_eq!(bars.get_pixel(265,216).0,[255,0,0]);
        doc["nodes"][0]["palette"]="gradient".into();
        let shade=paint(&doc).get_pixel(145,216).0;
        assert!(shade[0]>0 && shade[0]<255 && shade[1]==255);
        doc["nodes"][0]["caution"]=90.into();
        assert!(!parse_jsonc(&doc.to_string()).unwrap().diagnostics.is_empty());
    }

    #[test]
    fn gauges_render_six_shapes_with_threshold_and_visibility() {
        let mut outputs = std::collections::HashSet::new();
        for style in ["ticks","arc","double","dots","needle","bars"] {
            let mut doc=serde_json::json!({"version":1,"mask":"none","background":"#000000","nodes":[
                {"type":"progress","id":"test","x":120,"y":120,"width":240,"height":240,
                "gauge":style,"ticks":48,"value":60,"color":"#00FF00","alertColor":"#FF0000","warning":80,"background":"#333333"}
            ]});
            let paint=|v:&serde_json::Value|{
                let report=parse_jsonc(&v.to_string()).unwrap();
                assert!(report.diagnostics.is_empty(),"{:?}",report.diagnostics);
                ConfigRenderer::from_editor(report.config,"test",&BTreeMap::new()).render(&HudState::default())
            };
            let normal=paint(&doc);
            assert!(normal.pixels().any(|p|p.0==[0,255,0]));
            assert!(outputs.insert(normal.clone().into_raw()));
            doc["nodes"][0]["locked"]=true.into();
            assert_eq!(normal,paint(&doc));
            doc["nodes"][0]["value"]=80.into();
            assert!(paint(&doc).pixels().any(|p|p.0==[255,0,0]));
            doc["nodes"][0]["hidden"]=true.into();
            assert!(paint(&doc).pixels().all(|p|p.0==[0,0,0]));
            doc["nodes"][0]["ticks"]=121.into();
            assert!(!parse_jsonc(&doc.to_string()).unwrap().diagnostics.is_empty());
        }
    }

    #[test]
    fn default_template_renders_without_external_resources() {
        let report = parse_jsonc(include_str!("../assets/templates/default.jsonc")).unwrap();
        assert!(report.diagnostics.is_empty());
        let renderer = ConfigRenderer::from_editor(report.config, "default.jsonc", &BTreeMap::new());
        assert!(renderer.diagnostics().is_empty(), "{:?}", renderer.diagnostics());
        let frame = renderer.render(&HudState::default());
        assert_eq!(frame.dimensions(), (480, 480));
        assert_eq!(frame.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(frame.get_pixel(200, 167).0, [0x29, 0x3D, 0x55]);
    }

}

fn is_binding_key(key: &str) -> bool {
    key.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    })
}

fn blend(dst: &mut Rgb<u8>, src: [u8; 4], coverage: u8) {
    let alpha = (u32::from(src[3]) * u32::from(coverage) + 127) / 255;
    match alpha {
        0 => {}
        255 => *dst = Rgb([src[0], src[1], src[2]]),
        _ => {
            for (old, new) in dst.0.iter_mut().zip(src) {
                *old =
                    ((u32::from(*old) * (255 - alpha) + u32::from(new) * alpha + 127) / 255) as u8;
            }
        }
    }
}

fn store(canvas: &mut RgbImage, x: u32, y: u32, color: Color) {
    blend(canvas.get_pixel_mut(x, y), color.0, 255);
}

/// Half-open bounds for sampling at pixel centres.
fn samples(first: f32, last: f32, limit: u32) -> std::ops::Range<u32> {
    let index = |point: f32| ((point - 0.5).ceil() as u32).min(limit);
    index(first)..index(last)
}

/// Sample in display coordinates. Restrict work to the visible canvas even for oversized layers.
fn gauge_color(spec:&crate::config::Gauge,base:Color,min:f32,max:f32,u:f32,active:Color)->Color{
    if spec.palette=="solid" {return active;}
    let v=min+(max-min)*u;
    let mid=spec.caution.unwrap_or(min+(spec.warning-min)*0.65);
    if v>=spec.warning{return spec.alert;}
    if spec.palette=="zones"{return if v>=mid{spec.mid}else{base};}
    let (from,to,t)=if v<mid{
        (base,spec.mid,(v-min)/(mid-min))
    }else{
        (spec.mid,spec.alert,(v-mid)/(spec.warning-mid))
    };
    Color(std::array::from_fn(|i|{
        let a=from.0[i] as f32;
        (a+(to.0[i] as f32-a)*t.clamp(0.,1.)).round() as u8
    }))
}

fn paint_gauge(
    canvas: &mut RgbImage,
    [x, y, w, h]: [f32; 4],
    spec: &crate::config::Gauge,
    fraction: f32,
    sample: &dyn Fn(f32)->Color,
    track: Option<Color>,
) {
    let style = spec.style.as_str();
    let radius = w.min(h) * 0.5;
    let thick = spec.thickness.min(radius);
    let span = spec.end - spec.start;
    let ticks = spec.ticks as f32;
    let center = [x + w * 0.5, y + h * 0.5];
    let bars = style == "bars";
    let inner = (radius - thick * 3.0).max(0.);
    let needle = (spec.start + span * fraction).to_radians();
    let (sin, cos) = needle.sin_cos();
    for py in samples(y, y + h, HEIGHT) {
        let dy = py as f32 + 0.5 - center[1];
        if bars && dy.abs() > spec.thickness * 0.5 {
            continue;
        }
        for px in samples(x, x + w, WIDTH) {
            let dx = px as f32 + 0.5 - center[0];
            let at;
            let on = if bars {
                at=dx/w+0.5;
                let v = (dx / w + 0.5) * ticks;
                if v.fract() > 0.80 {
                    continue;
                }
                v.floor() < fraction * ticks
            } else {
                let rr = dx * dx + dy * dy;
                if rr > radius * radius || (style != "needle" && rr < inner * inner) {
                    continue;
                }
                let r = rr.sqrt();
                if style == "needle"
                    && (r <= thick * 0.6
                        || ((dx * cos + dy * sin).abs() <= thick * 0.16
                            && dx * sin - dy * cos > 0.
                            && r < radius - thick))
                {
                    store(canvas, px, py, spec.pointer.unwrap_or_else(||sample(fraction)));
                    continue;
                }
                if r < inner {
                    continue;
                }
                let deg = (dx.atan2(-dy).to_degrees() - spec.start).rem_euclid(360.);
                if deg > span {
                    continue;
                }
                let u = deg / span;
                at=u;
                let distance = radius - r;
                let v = u * ticks;
                let mask = match style {
                    "ticks" => {
                        v.fract() < 0.72
                            && distance
                                <= thick
                                    * if v.floor() as usize % 5 == 0 {
                                        1.6
                                    } else {
                                        1.0
                                    }
                    }
                    "dots" => {
                        let spacing = (radius - thick * 0.5) * span.to_radians() / ticks;
                        ((v.fract() - 0.5) * spacing).hypot(distance - thick * 0.5)
                            <= (thick * 0.5).min(spacing * 0.41)
                    }
                    "double" => {
                        distance <= thick * 0.6 || (thick..=thick * 1.32).contains(&distance)
                    }
                    _ => {
                        distance <= thick
                            || (distance >= thick * 1.4
                                && distance <= thick * 1.9
                                && v.fract() < 0.13)
                    }
                };
                if !mask {
                    continue;
                }
                fraction > 0. && u <= fraction
            };
            if let Some(color) = if on { Some(sample(at)) } else { track } {
                store(canvas, px, py, color)
            }
        }
    }
}

fn rectangle(canvas: &mut RgbImage, [x, y, w, h]: [f32; 4], radius: f32, color: Color) {
    if color.0[3] == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let radius = radius.min(w / 2.0).min(h / 2.0);
    for py in samples(y, y + h, HEIGHT) {
        let offset_y = py as f32 + 0.5 - y;
        let dy = offset_y - offset_y.clamp(radius, h - radius);
        for px in samples(x, x + w, WIDTH) {
            let offset_x = px as f32 + 0.5 - x;
            let dx = offset_x - offset_x.clamp(radius, w - radius);
            if dx * dx + dy * dy <= radius * radius {
                store(canvas, px, py, color);
            }
        }
    }
}

/// Even-odd fill with inclusive integer boundaries, matching legacy triangles.
fn polygon(canvas: &mut RgbImage, points: &[[f32; 2]], color: Color) {
    if points.len() < 3 || color.0[3] == 0 {
        return;
    }
    let first_y = points.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let last_y = points
        .iter()
        .map(|p| p[1])
        .fold(f32::NEG_INFINITY, f32::max);
    let mut intersections = Vec::with_capacity(points.len());
    let mut ink = [false; WIDTH as usize];
    for py in
        (first_y.ceil() as u32).min(HEIGHT)..(last_y.floor() as u32).saturating_add(1).min(HEIGHT)
    {
        let y = py as f32;
        ink.fill(false);
        intersections.clear();
        let mut mark = |left: f32, right: f32| {
            let first = (left.ceil() as usize).min(WIDTH as usize);
            let last = (right.floor() as i32 + 1).clamp(0, WIDTH as i32) as usize;
            if first < last {
                ink[first..last].fill(true);
            }
        };
        for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
            if a[1] == b[1] {
                if y == a[1] {
                    mark(a[0].min(b[0]), a[0].max(b[0]));
                }
                continue;
            }
            let (top, bottom) = if a[1] < b[1] { (a, b) } else { (b, a) };
            if y == bottom[1] {
                mark(bottom[0], bottom[0]);
            }
            if top[1] <= y && y < bottom[1] {
                intersections
                    .push(top[0] + (y - top[1]) / (bottom[1] - top[1]) * (bottom[0] - top[0]));
            }
        }
        intersections.sort_unstable_by(f32::total_cmp);
        for pair in intersections.chunks_exact(2) {
            mark(pair[0], pair[1]);
        }
        for (px, &covered) in ink.iter().enumerate() {
            if covered {
                store(canvas, px as u32, py, color);
            }
        }
    }
}

fn line(canvas: &mut RgbImage, start: [f32; 2], end: [f32; 2], width: f32, color: Color) {
    let [ax, ay] = start;
    let [bx, by] = end;
    let [dx, dy] = [bx - ax, by - ay];
    let length_squared = dx * dx + dy * dy;
    let radius = width / 2.0;
    // Offset by half a pixel so a one-pixel horizontal line at integer y
    // paints precisely the row y.
    for y in samples(ay.min(by) - radius + 0.5, ay.max(by) + radius + 0.5, HEIGHT) {
        for x in samples(ax.min(bx) - radius + 0.5, ax.max(bx) + radius + 0.5, WIDTH) {
            let [vx, vy] = [x as f32 - ax, y as f32 - ay];
            let t = if length_squared == 0.0 {
                0.0
            } else {
                ((vx * dx + vy * dy) / length_squared).clamp(0.0, 1.0)
            };
            if (vx - t * dx).powi(2) + (vy - t * dy).powi(2) <= radius * radius {
                store(canvas, x, y, color);
            }
        }
    }
}

fn arrow(canvas: &mut RgbImage, [x, y, w, h]: [f32; 4], direction: Direction, color: Color) {
    let shape = [
        [0.0, 0.32],
        [0.55, 0.32],
        [0.55, 0.0],
        [1.0, 0.5],
        [0.55, 1.0],
        [0.55, 0.68],
        [0.0, 0.68],
    ];
    let points = shape.map(|[u, v]| {
        let [a, b] = match direction {
            Direction::Right => [u, v],
            Direction::Left => [1.0 - u, v],
            Direction::Down => [v, u],
            Direction::Up => [v, 1.0 - u],
        };
        [x + a * (w - 1.0).max(0.0), y + b * (h - 1.0).max(0.0)]
    });
    polygon(canvas, &points, color);
}

fn known_icon(name: &str) -> bool {
    matches!(
        name,
        "arrow"
            | "arrow_up"
            | "arrow_down"
            | "arrow_left"
            | "arrow_right"
            | "triangle"
            | "check"
            | "cross"
            | "dot"
    )
}

fn icon(canvas: &mut RgbImage, [x, y]: [f32; 2], size: f32, name: &str, color: Color) {
    let bounds = [x, y, size, size];
    let point = |u: f32, v: f32| [x + u * (size - 1.0).max(0.0), y + v * (size - 1.0).max(0.0)];
    let stroke = (size / 8.0).max(1.0);
    match name {
        "arrow" | "arrow_right" => arrow(canvas, bounds, Direction::Right, color),
        "arrow_left" => arrow(canvas, bounds, Direction::Left, color),
        "arrow_up" => arrow(canvas, bounds, Direction::Up, color),
        "arrow_down" => arrow(canvas, bounds, Direction::Down, color),
        "triangle" => polygon(
            canvas,
            &[point(0.5, 0.0), point(1.0, 1.0), point(0.0, 1.0)],
            color,
        ),
        "dot" => rectangle(canvas, bounds, size / 2.0, color),
        "check" => {
            line(canvas, point(0.15, 0.52), point(0.40, 0.78), stroke, color);
            line(canvas, point(0.40, 0.78), point(0.85, 0.22), stroke, color);
        }
        "cross" => {
            line(canvas, point(0.2, 0.2), point(0.8, 0.8), stroke, color);
            line(canvas, point(0.8, 0.2), point(0.2, 0.8), stroke, color);
        }
        _ => unreachable!("validated built-in icon"),
    }
}

fn paint_background_view(canvas: &mut RgbImage, image: &RgbaImage, view: crate::config::BackgroundView) {
    let [x, y, w, h] = view.window(image.width(), image.height(), 1.0);
    // Sample from the original PNG, with the same nearest-pixel/alpha
    // treatment as ordinary image layers. Never transform a pre-cut square.
    let columns = std::array::from_fn::<_, { WIDTH as usize }, _>(|col| {
        ((x + (col as f64 + 0.5) * w / f64::from(WIDTH)) as u32).min(image.width() - 1)
    });
    for (col, row, out) in canvas.enumerate_pixels_mut() {
        let sy = ((y + (f64::from(row) + 0.5) * h / f64::from(HEIGHT)) as u32).min(image.height() - 1);
        blend(out, image.get_pixel(columns[col as usize], sy).0, 255);
    }
}

fn paint_image(canvas: &mut RgbImage, [x, y, w, h]: [f32; 4], image: &RgbaImage, fit: Fit) {
    let iw = image.width() as f32;
    let ih = image.height() as f32;
    let (draw_w, draw_h) = match fit {
        Fit::Fill => (w, h),
        Fit::Center => (iw, ih),
        Fit::Cover | Fit::Contain => {
            let (sx, sy) = (w / iw, h / ih);
            let scale = if fit == Fit::Cover {
                sx.max(sy)
            } else {
                sx.min(sy)
            };
            (iw * scale, ih * scale)
        }
    };
    let left = x + (w - draw_w) / 2.0;
    let top = y + (h - draw_h) / 2.0;
    for py in samples(top.max(y), (top + draw_h).min(y + h), HEIGHT) {
        let sy = ((py as f32 + 0.5 - top) / draw_h * ih) as u32;
        for px in samples(left.max(x), (left + draw_w).min(x + w), WIDTH) {
            let sx = ((px as f32 + 0.5 - left) / draw_w * iw) as u32;
            let rgba = image
                .get_pixel(sx.min(image.width() - 1), sy.min(image.height() - 1))
                .0;
            blend(canvas.get_pixel_mut(px, py), rgba, 255);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text(
    mut canvas: Option<&mut RgbImage>,
    text: &str,
    [x, y]: [f32; 2],
    size: f32,
    width: Option<f32>,
    align: Align,
    color: Color,
    preferred: &Font,
    fallback: &FontFace,
) -> Option<[f64; 4]> {
    if color.0[3] == 0 || (canvas.is_some() && (y - size.ceil() > HEIGHT as f32 || x >= WIDTH as f32
        || width.is_some_and(|w| x + w <= 0.0))) {
        return None;
    }
    let mut bounds: Option<[i32; 4]> = None;
    let glyph = |ch| {
        if preferred.has_glyph(ch) {
            (preferred, ch)
        } else {
            (fallback.font(), fallback.glyph_or_placeholder(ch))
        }
    };
    let mut top = y.round() as i32;
    for text_line in text.lines() {
        let measured: i32 = text_line
            .chars()
            .map(|ch| {
                let (font, ch) = glyph(ch);
                font.metrics(ch, size).advance_width as i32
            })
            .sum();
        let extra = width.map_or(0, |w| (w as i32 - measured).max(0));
        let inset = match align {
            Align::Left => 0,
            Align::Center => extra / 2,
            Align::Right => extra,
        };
        // Every glyph on a line shares one baseline. Top-aligning each glyph's
        // tight bitmap would push lowercase letters and other short glyphs up
        // to the tallest ascender, so their bottoms would never line up.
        let baseline = {
            let ascent = text_line.chars().map(|ch| {
                let (font, ch) = glyph(ch);
                let metrics = font.metrics(ch, size);
                if metrics.width == 0 || metrics.height == 0 { 0 }
                else { metrics.ymin + metrics.height as i32 }
            }).max().unwrap_or(0).max(0);
            top + ascent
        };
        let mut pen = x.round() + inset as f32;
        let box_left = x.round() as i32;
        let box_right = width.map(|w| (x + w).round() as i32).unwrap_or(i32::MAX);
        for ch in text_line.chars() {
            let (font, ch) = glyph(ch);
            let metrics = font.metrics(ch, size);
            let left = pen as i32 + metrics.xmin;
            pen += metrics.advance_width;
            let glyph_top = baseline - metrics.ymin - metrics.height as i32;
            if metrics.width == 0 || metrics.height == 0 { continue; }
            let ink_left = left.max(box_left);
            let ink_right = (left + metrics.width as i32).min(box_right);
            if ink_left >= ink_right { continue; }
            if canvas.is_none() {
                let bottom = glyph_top + metrics.height as i32;
                bounds = Some(match bounds {
                    Some([l, t, r, b]) => [l.min(ink_left), t.min(glyph_top), r.max(ink_right), b.max(bottom)],
                    None => [ink_left, glyph_top, ink_right, bottom],
                });
                continue;
            }
            let col_start = (ink_left.max(0) - left) as usize;
            let col_end = (ink_right.min(WIDTH as i32) - left).max(0) as usize;
            let row_start = (-glyph_top).max(0) as usize;
            let row_end = ((HEIGHT as i32 - glyph_top).max(0) as usize).min(metrics.height);
            if col_start >= col_end || row_start >= row_end {
                continue;
            }
            let (_, bitmap) = font.rasterize(ch, size);
            let canvas = canvas.as_deref_mut().expect("paint mode");
            for row in row_start..row_end {
                for col in col_start..col_end {
                    let alpha = bitmap[row * metrics.width + col];
                    let dst =
                        canvas.get_pixel_mut((left + col as i32) as u32, (glyph_top + row as i32) as u32);
                    blend(dst, color.0, alpha);
                }
            }
        }
        top += preferred
            .horizontal_line_metrics(size)
            .map_or(size, |m| m.new_line_size)
            .round()
            .max(1.0) as i32;
        if canvas.is_some() && top >= HEIGHT as i32 {
            break;
        }
    }
    bounds.map(|[l, t, r, b]| [l as f64, t as f64, (r - l) as f64, (b - t) as f64])
}

#[cfg(test)]
mod fan_binding_tests {
    use super::*;

    #[test]
    fn fan_and_motherboard_bindings_use_bridge_fields_and_units() {
        let state = HudState {
            cpu_fan_rpm: Some(804.0),
            pump_rpm: Some(2094.0),
            sys_fan_rpm: Some(0.0),
            gpu_fan_rpm: Some(1250.0),
            mb_temp: Some(42.0),
            ..HudState::default()
        };
        let labels = BTreeMap::new();
        for (key, expected) in [
            ("cpu_fan_rpm", "804 RPM"),
            ("pump_rpm", "2094 RPM"),
            ("sys_fan_rpm", "0 RPM"),
            ("gpu_fan_rpm", "1250 RPM"),
            ("mb_temp", "42°C"),
        ] {
            assert_eq!(format_text("", Some(key), None, "N/A", 0, &labels, &state), expected, "{key}");
        }
        assert_eq!(
            format_text("", Some("cpu.fan_rpm"), Some(" rpm"), "N/A", 0, &labels, &state),
            "804 rpm"
        );
        let missing = HudState::default();
        assert_eq!(
            format_text("", Some("pump_rpm"), None, "N/A", 0, &labels, &missing),
            "N/A"
        );
    }
}


#[cfg(all(test, feature = "sensor-review"))]
#[test]
fn dynamic_catalog_binds_from_fresh_values_with_the_pinned_unit_or_falls_back() {
    use crate::telemetry::catalog::{Catalog, Kind, Sensor, fixture_id};
    let id = fixture_id();
    let binding = format!("lhm.{id}");
    let row = Sensor { id: id.clone(), name: "主板电压".into(), hardware: "Board".into(),
        kind: Kind::Voltage, value: Some(1.125) };
    let mut state = HudState::default();
    let text = |state: &HudState| format_text("", Some(&binding), None, "N/A", 3, &BTreeMap::new(), state);
    assert_eq!(text(&state), "N/A");
    state.catalog = Some(std::sync::Arc::new(Catalog { timestamp_ms: 1, partial: false,
        sensors: BTreeMap::from([(id, row)]) }));
    assert_eq!(text(&state), "1.125 V");
    let layout = serde_json::json!({"version":1,"nodes":[{"id":"voltage","type":"text","text":"",
        "data": binding,"x":200,"y":150,"size":20}]}).to_string();
    assert_eq!(layout_sensor_keys(&layout), Some(vec![binding]));
    let parsed = crate::config::parse_jsonc(&layout).unwrap();
    let renderer = ConfigRenderer::new(parsed.config, "sensor-case.jsonc");
    assert_eq!(renderer.usable_node_count(), 1, "{:?}", renderer.diagnostics());
    assert_ne!(renderer.render(&state), renderer.render(&HudState::default()));
}

#[cfg(all(test, feature = "sensor-review"))]
#[test]
fn only_effective_painted_telemetry_bindings_need_lhm() {
    let demand = |kind:&str, text:&str, key:Option<&str>| {
        let mut layer = serde_json::json!({"id":"layer","type":kind,"color":"#AA0011"});
        if kind == "text" { layer["text"] = serde_json::json!(text); }
        else {
            layer["width"] = serde_json::json!(42);
            layer["height"] = serde_json::json!(12);
        }
        if let Some(key) = key { layer["data"] = serde_json::json!(key); }
        let source = serde_json::json!({"version":1,"nodes":[layer]}).to_string();
        let parsed = crate::config::parse_jsonc(&source).unwrap();
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        ConfigRenderer::from_editor(parsed.config, "fixture.jsonc", &BTreeMap::new()).needs_lhm()
    };
    assert!(!demand("text", "plain text", None));
    assert!(!demand("text", "{{cpu.temp}}", None));
    assert!(demand("text", "", Some("cpu.load")));
    assert!(demand("text", "{mem.total_mb}", None));
    assert!(demand("text", "{sys.online}", None));
    assert!(demand("progress", "", Some("cpu.temp")));
    assert!(demand("text", "", Some(&format!("lhm.{}", "a".repeat(64)))));
}

#[cfg(all(test, not(feature = "sensor-review")))]
#[test]
fn a_shared_layout_renders_catalog_fallback_without_a_catalogue_provider() {
    let binding = format!("lhm.{}", "a".repeat(64));
    let state = HudState::default();
    assert_eq!(format_text("", Some(&binding), None, "N/A", 1, &BTreeMap::new(), &state), "N/A");
    let layout = serde_json::json!({"version":1,"nodes":[{"id":"from-self-use","type":"text","text":"",
        "data":binding,"x":200,"y":150,"size":20}]}).to_string();
    let renderer = ConfigRenderer::new(crate::config::parse_jsonc(&layout).unwrap().config, "shared.jsonc");
    assert_eq!(renderer.usable_node_count(), 1, "{:?}", renderer.diagnostics());
}

#[cfg(all(test, feature = "sensor-review"))]
#[test]
fn sensor_bindings_follow_the_rendered_jsonc_scene_not_strings_or_shadowed_data() {
    let config = r##"{
      // JSONC and the same semantics as format_text/progress rendering.
      "version": 1,
      "nodes": [
        {"id":"temp","type":"text","text":"{data.gpu.temp}","data":"cpu.temp"},
        {"id":"hint","type":"text","text":"gpu.power is not a binding"},
        {"id":"group","type":"group","children":[
          {"id":"mem","type":"text","data":"mem.total_mb"},
          {"id":"usage","type":"progress","width":42,"height":12,"color":"#00AA33","data":"cpu_load"},
        ]},
      ],
    }"##;
    assert_eq!(layout_sensor_keys(config), Some(vec!["cpu_load".into(), "gpu_temp".into(), "mem_total_mb".into()]));
    assert_eq!(layout_sensor_keys("{ broken"), None);
    let state = HudState { mem_total_mb: Some(32768.0), ..Default::default() };
    let Some(Reading::Number(Some(n), unit)) = reading(&state, "data.mem.total_mb") else { panic!("missing binding") };
    assert_eq!((n,unit), (32768.0, " MB"));
}
