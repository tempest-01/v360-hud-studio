//! Bitmap text rendering with fontdue.
//!
//! The HUD mixes Chinese labels and monospaced Latin numerals, so glyphs are
//! rasterised one by one and placed with their own advance. Kerning and
//! complex shaping are not needed for this layout.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use fontdue::{Font, FontSettings};
use image::{Rgb, RgbImage};

/// A font file plus the size it is rasterised at.
#[derive(Clone)]
pub struct FontFace {
    font: Arc<Font>,
    size: u32,
}

/// Horizontal text alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// The fonts used by the HUD.
#[derive(Clone)]
pub struct Fonts {
    pub title: FontFace,
    pub label_cn: FontFace,
    pub latin: FontFace,
    pub latin_small: FontFace,
    pub value: FontFace,
    pub value_small: FontFace,
    pub metric: FontFace,
    pub metric_small: FontFace,
    pub big_cn: FontFace,
    /// Font load and glyph coverage problems, for startup diagnostics.
    pub missing: Vec<String>,
}

fn settings() -> FontSettings {
    FontSettings {
        collection_index: 0,
        scale: 40.0,
        load_substitutions: false,
    }
}

include!(concat!(env!("OUT_DIR"), "/font-ids.rs"));
const TITLE_BYTES: &[u8] = include_bytes!("../assets/fonts/open/SmileySans-Oblique.ttf");
const LABEL_BYTES: &[u8] = include_bytes!("../assets/fonts/open/SourceHanSansSC-Bold.otf");
const METRIC_BYTES: &[u8] = include_bytes!("../assets/fonts/open/JetBrainsMono-Bold.ttf");

// Fixed HUD labels and the alphabet emitted by the telemetry formatters.
const TITLE_TEXT: &str = "系统监控?";
const LABEL_TEXT: &str = concat!(
    "CPU温度GPU温度内存占用// SYSTEM SYS.ONLINE SYS.STALE ",
    "V360 HUD CPU TEMP GPU TEMP MEMORY UTILIZATION?",
);
const METRIC_TEXT: &str = "0123456789-+.%°C N/A W RPM MB GPU FAN CPU PWR GPU PWR VRAM NaN inf?";

fn check_font(font: &Font, name: &str, required: &str, missing: &mut Vec<String>) -> bool {
    let absent: BTreeSet<_> = required.chars().filter(|&ch| !font.has_glyph(ch)).collect();
    if absent.is_empty() {
        return true;
    }
    let details: Vec<_> = absent
        .iter()
        .map(|&ch| format!("{ch:?} (U+{:04X})", u32::from(ch)))
        .collect();
    missing.push(format!("{name} missing glyphs: {}", details.join(", ")));
    false
}

fn pick_font(
    name: &str,
    bytes: &'static [u8],
    id: Option<usize>,
    required: &str,
    system: &Path,
    fallbacks: &[&str],
    missing: &mut Vec<String>,
) -> Arc<Font> {
    let mut partial = None;
    let mut consider = |name: &str, parsed: Result<Font, &str>| match parsed {
        Ok(font) if check_font(&font, name, required, missing) => Some(Arc::new(font)),
        Ok(font) => {
            partial.get_or_insert(font);
            None
        }
        Err(err) => {
            missing.push(format!("{name}: {err}"));
            None
        }
    };

    if let Some(font) = consider(name, Font::from_embedded_bytes_lazy(bytes, settings(), id)) {
        return font;
    }
    for fallback in fallbacks {
        let path = system.join(fallback);
        match std::fs::read(&path) {
            Ok(bytes) => {
                if let Some(font) =
                    consider(&path.to_string_lossy(), Font::from_bytes_lazy(bytes, settings()))
                {
                    return font;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                consider(&path.to_string_lossy(), Err("unreadable"));
            }
        }
    }
    if let Some(font) = partial {
        missing.push(format!("{name}: no font covers all required glyphs"));
        return Arc::new(font);
    }
    panic!("no usable font for {name}: {}", missing.join("; "));
}

#[cfg(test)]
mod lazy_test {
    use super::*;

    #[test]
    fn embedded_precomputed_identity_matches_runtime_hash_with_unchanged_pixels() {
        for (index,bytes) in [TITLE_BYTES,LABEL_BYTES,METRIC_BYTES].into_iter().enumerate(){
            let known = Font::from_embedded_bytes_lazy(bytes,settings(),FONT_IDS[index]).unwrap();
            let normal = Font::from_bytes_lazy(bytes,settings()).unwrap();
            assert_eq!(known.file_hash(),normal.file_hash());
            for ch in "测试42°C".chars() {assert_eq!(known.rasterize(ch,15.0),normal.rasterize(ch,15.0))}
        }
    }

    #[test]
    fn fontdue_lazy_has_exact_eager_coverage_metrics_and_pixels() {
        for bytes in [METRIC_BYTES, TITLE_BYTES, LABEL_BYTES] {
            let eager = Font::from_bytes(bytes, settings()).unwrap();
            let lazy = Font::from_bytes_lazy(bytes, settings()).unwrap();
            assert_eq!(lazy.name(), eager.name());
            assert_eq!(lazy.file_hash(), eager.file_hash());
            assert_eq!(lazy.glyph_count(), eager.glyph_count());
            assert_eq!(lazy.chars(), eager.chars());
            for ch in "测试显卡风扇龘Café 0−温度?\u{10ffff}".chars() {
                for size in [11.0, 32.5, 77.0] {
                    assert_eq!(lazy.metrics(ch, size), eager.metrics(ch, size), "{ch} {size}");
                    assert_eq!(lazy.rasterize(ch, size), eager.rasterize(ch, size), "{ch} {size}");
                }
            }
        }
    }

    #[test]
    fn simultaneous_lazy_readers_keep_the_same_bytes_through_churn() {
        let face = Font::from_bytes_lazy(LABEL_BYTES, settings()).unwrap();
        let reference = face.rasterize('温', 32.0);
        std::thread::scope(|jobs| {
            for worker in 0..4 {
                let face = &face;
                let reference = &reference;
                jobs.spawn(move || {
                    for i in 0..384 {
                        let ch = char::from_u32(0x4e00 + worker * 384 + i).unwrap();
                        assert!(face.has_glyph(ch));
                        let (metrics, bitmap) = face.rasterize(ch, 16.0);
                        assert_eq!(bitmap.len(), metrics.width * metrics.height);
                        assert_eq!(&face.rasterize('温', 32.0), reference);
                    }
                });
            }
        });
    }
}

static FONT_CACHE: Mutex<Option<Fonts>> = Mutex::new(None);
impl Fonts {
    pub fn release_idle_cache() {
        // Existing renderers retain their own Arc; this drops only unused cache ownership.
        FONT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    /// Load the embedded fonts, falling back to installed Windows fonts.
    pub fn load() -> Self {
        FONT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Fonts::load_uncached).clone()
    }

    pub(crate) fn by_name(&self, name: &str) -> Option<&FontFace> {
        Some(match name {
            "title" => &self.title,
            "label_cn" => &self.label_cn,
            "big_cn" => &self.big_cn,
            "latin" => &self.latin,
            "latin_small" => &self.latin_small,
            "value" => &self.value,
            "value_small" => &self.value_small,
            "metric" => &self.metric,
            "metric_small" => &self.metric_small,
            _ => return None,
        })
    }

    fn load_uncached() -> Self {
        let mut missing = Vec::new();
        let system = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        let cjk_fallbacks = ["msyhbd.ttc", "simhei.ttf"];
        let title = pick_font(
            "SmileySans-Oblique.ttf",
            TITLE_BYTES,
            FONT_IDS[0],
            TITLE_TEXT,
            &system,
            &cjk_fallbacks,
            &mut missing,
        );
        let label = pick_font(
            "SourceHanSansSC-Bold.otf",
            LABEL_BYTES,
            FONT_IDS[1],
            LABEL_TEXT,
            &system,
            &cjk_fallbacks,
            &mut missing,
        );
        let mono = pick_font(
            "JetBrainsMono-Bold.ttf",
            METRIC_BYTES,
            FONT_IDS[2],
            METRIC_TEXT,
            &system,
            &["consolab.ttf", "courbd.ttf"],
            &mut missing,
        );
        let face = |font: &Arc<Font>, size| FontFace {
            font: Arc::clone(font),
            size,
        };

        Self {
            title: face(&title, 92),
            label_cn: face(&label, 11),
            big_cn: face(&label, 14),
            latin: face(&label, 12),
            latin_small: face(&label, 10),
            value: face(&mono, 15),
            value_small: face(&mono, 13),
            metric: face(&mono, 27),
            metric_small: face(&mono, 19),
            missing,
        }
    }
}

impl FontFace {
    pub(crate) fn font(&self) -> &Font {
        &self.font
    }

    pub(crate) fn glyph_or_placeholder(&self, ch: char) -> char {
        if self.font.has_glyph(ch) {
            return ch;
        }
        // Custom text can introduce glyphs outside the startup checks. Warn
        // only once per font and character, even during repeated HUD renders.
        static REPORTED: LazyLock<Mutex<HashSet<(usize, char)>>> =
            LazyLock::new(|| Mutex::new(HashSet::new()));
        if REPORTED
            .lock()
            .expect("glyph warning lock")
            .insert((self.font.file_hash(), ch))
        {
            eprintln!(
                "WARN fonts: {} missing glyph {ch:?} (U+{:04X})",
                self.font.name().unwrap_or("unnamed font"),
                u32::from(ch)
            );
        }
        // The coverage check includes '?'. If it too is missing, fontdue
        // renders the font's .notdef glyph for the original character.
        if self.font.has_glyph('?') { '?' } else { ch }
    }

    /// Total advance width of `text` in pixels.
    pub fn measure(&self, text: &str) -> u32 {
        text.chars()
            .map(|ch| {
                self.font
                    .metrics(self.glyph_or_placeholder(ch), self.size as f32)
                    .advance_width as u32
            })
            .sum()
    }

    /// Draw `text` with its top-left corner at `(x, y)`.
    pub fn draw(&self, canvas: &mut RgbImage, text: &str, x: i32, y: i32, color: Rgb<u8>) {
        let mut pen = x as f32;
        for ch in text.chars() {
            let ch = self.glyph_or_placeholder(ch);
            let (metrics, bitmap) = self.font.rasterize(ch, self.size as f32);
            // metrics.ymin is the offset from the baseline to the bottom of
            // the bitmap and is negative. To place the bitmap's top-left at
            // (x, y) the baseline must sit at y - ymin, which makes the first
            // bitmap row land exactly on y.
            let baseline = y - metrics.ymin;
            for row in 0..metrics.height {
                for col in 0..metrics.width {
                    let alpha = bitmap[row * metrics.width + col] as u32;
                    if alpha == 0 {
                        continue;
                    }
                    let px = (pen as i32) + metrics.xmin + col as i32;
                    let py = baseline + metrics.ymin + row as i32;
                    if px < 0 || py < 0 {
                        continue;
                    }
                    let (px, py) = (px as u32, py as u32);
                    if px >= canvas.width() || py >= canvas.height() {
                        continue;
                    }
                    let dst = canvas.get_pixel_mut(px, py);
                    let a = alpha as f32 / 255.0;
                    for c in 0..3 {
                        let src = color.0[c] as f32;
                        let old = dst.0[c] as f32;
                        dst.0[c] = ((old * (1.0 - a) + src * a).round() as u8).min(255);
                    }
                }
            }
            pen += self.font.metrics(ch, self.size as f32).advance_width;
        }
    }

    /// Draw `text` aligned inside `[x, x + width)`.
    pub fn draw_aligned(
        &self,
        canvas: &mut RgbImage,
        text: &str,
        x: i32,
        y: i32,
        width: i32,
        align: Align,
        color: Rgb<u8>,
    ) {
        let text_width = self.measure(text) as i32;
        let start = match align {
            Align::Left => x,
            Align::Center => x + (width - text_width) / 2,
            Align::Right => x + width - text_width,
        };
        self.draw(canvas, text, start, y, color);
    }

    /// Height of a line of text in pixels.
    pub fn line_height(&self) -> u32 {
        self.font
            .horizontal_line_metrics(self.size as f32)
            .map(|m| m.new_line_size as u32)
            .unwrap_or(self.size)
    }
}

/// Font lookup keyed by a short name, used by the configuration loader.
pub type FontMap = HashMap<String, FontFace>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_fonts_load_without_missing_entries() {
        let fonts = Fonts::load();
        assert!(
            fonts.missing.is_empty(),
            "font loading reported problems: {:?}",
            fonts.missing
        );
    }

    #[test]
    fn chinese_glyphs_render_with_real_ink() {
        let fonts = Fonts::load();
        let mut canvas = RgbImage::new(200, 120);
        canvas.put_pixel(0, 0, Rgb([0, 0, 0]));
        fonts
            .title
            .draw(&mut canvas, "系统监控", 4, 4, Rgb([255, 255, 255]));
        let lit = canvas.pixels().filter(|p| p.0 != [0, 0, 0]).count();
        assert!(lit > 500, "Chinese text produced too few pixels: {lit}");
    }

    #[test]
    fn monospace_digits_have_equal_advance() {
        let fonts = Fonts::load();
        let a = fonts.metric.measure("0");
        let b = fonts.metric.measure("8");
        let c = fonts.metric.measure("00");
        assert_eq!(a, b);
        assert_eq!(c, a * 2);
    }
}

#[cfg(test)]
mod glyph_tests {
    use super::*;

    /// Rasterise one character and report the lit pixel count.
    fn ink(face: &FontFace, ch: char) -> (usize, i32, i32, i32, i32) {
        let mut canvas = RgbImage::new(160, 160);
        face.draw(&mut canvas, &ch.to_string(), 40, 40, Rgb([255, 255, 255]));
        let mut count = 0;
        let (mut minx, mut miny, mut maxx, mut maxy) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for (x, y, p) in canvas.enumerate_pixels() {
            if p.0 != [0, 0, 0] {
                count += 1;
                minx = minx.min(x as i32);
                miny = miny.min(y as i32);
                maxx = maxx.max(x as i32);
                maxy = maxy.max(y as i32);
            }
        }
        (count, minx, miny, maxx, maxy)
    }

    #[test]
    fn every_character_of_the_hud_strings_renders_ink() {
        let fonts = Fonts::load();
        for (face, text) in [
            (&fonts.title, TITLE_TEXT),
            (&fonts.label_cn, LABEL_TEXT),
            (&fonts.metric, METRIC_TEXT),
        ] {
            for ch in text.chars().collect::<BTreeSet<_>>() {
                assert!(face.font.has_glyph(ch), "missing glyph {ch:?}");
                if ch == ' ' {
                    assert!(face.measure(" ") > 0, "space must advance the pen");
                    continue;
                }
                let (count, minx, miny, maxx, maxy) = ink(face, ch);
                assert!(count > 0, "character '{ch}' produced no ink");
                assert!(
                    minx >= 0 && maxx < 160,
                    "character '{ch}' ink left the canvas"
                );
                assert!(
                    miny >= 0 && maxy < 160,
                    "character '{ch}' ink left the canvas"
                );
            }
        }
    }

    #[test]
    fn missing_required_glyph_is_reported_and_replaced() {
        let fonts = Fonts::load();
        let mut problems = Vec::new();
        assert!(!check_font(
            &fonts.metric.font,
            "JetBrains Mono",
            "终终",
            &mut problems
        ));
        assert_eq!(problems, ["JetBrains Mono missing glyphs: '终' (U+7EC8)"]);
        assert_eq!(fonts.metric.measure("终"), fonts.metric.measure("?"));
        assert_eq!(ink(&fonts.metric, '终'), ink(&fonts.metric, '?'));
    }

    #[test]
    fn incomplete_embedded_font_can_fall_back_to_a_covering_font() {
        let dir = std::env::temp_dir().join(format!("vh-font-fallback-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("SourceHanSansSC-Bold.otf"), LABEL_BYTES).unwrap();
        let mut problems = Vec::new();
        let font = pick_font(
            "JetBrains Mono",
            METRIC_BYTES,
            FONT_IDS[2],
            "终",
            &dir,
            &["SourceHanSansSC-Bold.otf"],
            &mut problems,
        );
        assert!(font.has_glyph('终'));
        assert_eq!(problems, ["JetBrains Mono missing glyphs: '终' (U+7EC8)"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn latin_letters_render_in_the_chinese_face() {
        let fonts = Fonts::load();
        for ch in "CPUGPUTEMP".chars() {
            let (count, _, _, _, _) = ink(&fonts.label_cn, ch);
            assert!(count > 0, "latin '{ch}' has no ink in the CJK face");
        }
    }
}
