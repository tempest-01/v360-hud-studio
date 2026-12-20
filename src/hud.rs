//! Shared telemetry state and safe-area guide for the 480 × 480 display.

use image::{Rgb, RgbImage};

use crate::telemetry::Reading;

pub const WIDTH: u32 = 480;
pub const HEIGHT: u32 = 480;

/// Centre of the circular visible area.
pub const CIRCLE_CENTER: (f32, f32) = (240.0, 240.0);
/// Conservative radius: keeps content clear of the round bezel.
pub const CIRCLE_RADIUS: f32 = 220.0;

pub const WHITE: Rgb<u8> = Rgb([255, 255, 255]);
const BLACK: Rgb<u8> = Rgb([0, 0, 0]);

/// Values the HUD displays.
#[derive(Debug, Clone, Default)]
pub struct HudState {
    #[cfg(feature = "sensor-review")]
    pub catalog: Option<std::sync::Arc<crate::telemetry::catalog::Catalog>>,
    pub cpu_temp: Option<f64>,
    pub cpu_load: Option<f64>,
    pub cpu_power: Option<f64>,
    pub gpu_temp: Option<f64>,
    pub gpu_load: Option<f64>,
    pub gpu_power: Option<f64>,
    pub gpu_fan_rpm: Option<f64>,
    pub gpu_mem_used_mb: Option<f64>,
    pub gpu_mem_total_mb: Option<f64>,
    pub cpu_fan_rpm: Option<f64>,
    pub sys_fan_rpm: Option<f64>,
    pub pump_rpm: Option<f64>,
    pub mb_temp: Option<f64>,
    pub mem_percent: Option<f64>,
    pub mem_used_mb: Option<f64>,
    pub mem_total_mb: Option<f64>,
    pub online: bool,
}

impl HudState {
    /// Bit-exact display inputs. E.g. +0.0 and -0.0 format differently.
    pub(crate) fn same_render_inputs(&self, other: &Self) -> bool {
        #[cfg(feature = "sensor-review")]
        match (&self.catalog, &other.catalog) {
            (None, None) => (),
            (Some(left), Some(right)) if std::sync::Arc::ptr_eq(left, right) => (),
            _ => return false,
        }
        macro_rules! same { ($($field:ident),* $(,)?) => {
            $(self.$field.map(f64::to_bits) == other.$field.map(f64::to_bits))&&*
        }; }
        self.online == other.online && same!(
            cpu_temp, cpu_load, cpu_power, gpu_temp, gpu_load, gpu_power, gpu_fan_rpm,
            gpu_mem_used_mb, gpu_mem_total_mb, cpu_fan_rpm, sys_fan_rpm, pump_rpm, mb_temp,
            mem_percent, mem_used_mb, mem_total_mb,
        )
    }

    /// Build the display state from a sensor reading.
    pub fn from_reading(reading: &Reading) -> Self {
        let v = &reading.values;
        let mem_percent = v.mem_percent.or_else(|| {
            match (v.mem_used_mb, v.mem_total_mb) {
                (Some(used), Some(total)) if total > 0.0 => Some(used / total * 100.0),
                _ => None,
            }
        });
        Self {
            #[cfg(feature = "sensor-review")]
            catalog: if reading.online { v.catalog.clone() } else { None },
            cpu_temp: v.cpu_temp,
            cpu_load: v.cpu_load,
            cpu_power: v.cpu_power,
            gpu_temp: v.gpu_temp,
            gpu_load: v.gpu_load,
            gpu_power: v.gpu_power,
            gpu_fan_rpm: v.gpu_fan_rpm,
            gpu_mem_used_mb: v.gpu_mem_used_mb,
            gpu_mem_total_mb: v.gpu_mem_total_mb,
            cpu_fan_rpm: v.cpu_fan_rpm,
            sys_fan_rpm: v.sys_fan_rpm,
            pump_rpm: v.pump_rpm,
            mb_temp: v.mb_temp,
            mem_percent,
            mem_used_mb: v.mem_used_mb,
            mem_total_mb: v.mem_total_mb,
            online: reading.online,
        }
    }
}

/// Paint every pixel outside the visible circle black.
pub fn apply_round_mask(canvas: &mut RgbImage) {
    let (cx, cy) = CIRCLE_CENTER;
    let r2 = CIRCLE_RADIUS * CIRCLE_RADIUS;
    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            if dx * dx + dy * dy > r2 {
                canvas.put_pixel(x, y, BLACK);
            }
        }
    }
}

/// Draw a dashed circle outline, used only in the safe-area preview.
pub fn draw_dashed_circle(canvas: &mut RgbImage, color: Rgb<u8>) {
    let (cx, cy) = CIRCLE_CENTER;
    let radius = CIRCLE_RADIUS;
    let circumference = 2.0 * std::f32::consts::PI * radius;
    let dashes = 72usize;
    for i in 0..dashes {
        if i % 2 == 1 {
            continue;
        }
        let a0 = i as f32 / dashes as f32 * std::f32::consts::TAU;
        let a1 = (i + 1) as f32 / dashes as f32 * std::f32::consts::TAU;
        let steps = 8;
        for s in 0..steps {
            let t = s as f32 / steps as f32;
            let a = a0 + (a1 - a0) * t;
            let px = (cx + radius * a.cos()) as i32;
            let py = (cy + radius * a.sin()) as i32;
            if px >= 0 && py >= 0 && (px as u32) < canvas.width() && (py as u32) < canvas.height() {
                canvas.put_pixel(px as u32, py as u32, color);
            }
        }
    }
    let _ = circumference;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_mask_blackens_the_corners() {
        let mut canvas = RgbImage::from_pixel(WIDTH, HEIGHT, WHITE);
        apply_round_mask(&mut canvas);
        assert_eq!(*canvas.get_pixel(0, 0), BLACK, "top-left must be black");
        assert_eq!(*canvas.get_pixel(WIDTH - 1, 0), BLACK, "top-right must be black");
        assert_eq!(*canvas.get_pixel(0, HEIGHT - 1), BLACK, "bottom-left must be black");
        assert_eq!(
            *canvas.get_pixel(WIDTH - 1, HEIGHT - 1),
            BLACK,
            "bottom-right must be black"
        );
        assert_ne!(*canvas.get_pixel(240, 240), BLACK, "centre must stay visible");
    }

}
