//! Frame encoding for the 480x480 display.
//!
//! The controller expects UYVY (YUV 4:2:2) with BT.601 limited range, framed
//! by an 8-byte header and an 8-byte trailer.

use image::RgbImage;

use crate::{config_render::ConfigRenderer, hud::HudState};

pub const WIDTH: usize = 480;
pub const HEIGHT: usize = 480;
pub const PAYLOAD_SIZE: usize = WIDTH * HEIGHT * 2;

pub const FRAME_HEADER: [u8; 8] = [0xFF, 0x00, 0x00, 0x00, 0x00, 0x1E, 0x01, 0xE0];
pub const FRAME_TRAILER: [u8; 8] = [0xFF, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
pub const FRAME_SIZE: usize = 8 + PAYLOAD_SIZE + 8;

/// Encode an RGB image as UYVY (YUV 4:2:2).
///
/// BT.601 studio swing: Y = 0.257R + 0.504G + 0.098B + 16,
/// U = -0.148R - 0.291G + 0.439B + 128, V = 0.439R - 0.368G - 0.071B + 128.
/// Each horizontal pixel pair shares one U and one V sample, taken as the
/// average of the two pixels.
#[cfg(test)]
pub fn encode_uyvy(image: &RgbImage) -> Vec<u8> {
    let mut out = vec![0; image.width() as usize * image.height() as usize * 2];
    encode_uyvy_into(image, &mut out);
    out
}

fn encode_uyvy_into(image: &RgbImage, out: &mut [u8]) {
    let (width, height) = (image.width() as usize, image.height() as usize);
    assert_eq!(width % 2, 0, "UYVY needs an even width");
    let pixels = image.as_raw();
    assert_eq!(pixels.len(), width * height * 3);
    assert_eq!(out.len(), width * height * 2);

    for row in 0..height {
        let row_start = row * width;
        for x in (0..width).step_by(2) {
            let i0 = (row_start + x) * 3;
            let i1 = (row_start + x + 1) * 3;

            let rgb = |i: usize| {
                (
                    pixels[i] as f32,
                    pixels[i + 1] as f32,
                    pixels[i + 2] as f32,
                )
            };
            let (r0, g0, b0) = rgb(i0);
            let (r1, g1, b1) = rgb(i1);

            let y0 = (0.257 * r0 + 0.504 * g0 + 0.098 * b0 + 16.0).clamp(0.0, 255.0) as u8;
            let y1 = (0.257 * r1 + 0.504 * g1 + 0.098 * b1 + 16.0).clamp(0.0, 255.0) as u8;

            let u0 = (-0.148 * r0 - 0.291 * g0 + 0.439 * b0 + 128.0).clamp(0.0, 255.0);
            let u1 = (-0.148 * r1 - 0.291 * g1 + 0.439 * b1 + 128.0).clamp(0.0, 255.0);
            let v0 = (0.439 * r0 - 0.368 * g0 - 0.071 * b0 + 128.0).clamp(0.0, 255.0);
            let v1 = (0.439 * r1 - 0.368 * g1 - 0.071 * b1 + 128.0).clamp(0.0, 255.0);

            let u = (((u0 + u1) * 0.5) as u8).min(255);
            let v = (((v0 + v1) * 0.5) as u8).min(255);

            let dst = (row * width + x) * 2;
            out[dst] = u;
            out[dst + 1] = y0;
            out[dst + 2] = v;
            out[dst + 3] = y1;
        }
    }
}

/// One reused RGB buffer and, for USB only, one reused full packet. Reusing a
/// packet changes neither write frequency nor the hardware protocol.
pub struct FrameCache {
    canvas: RgbImage,
    packet: Option<Vec<u8>>,
    recode: bool,
    last_static_inputs: Option<HudState>,
}

impl FrameCache {
    pub fn new() -> Self {
        Self { canvas: RgbImage::new(WIDTH as u32, HEIGHT as u32), packet: None,
            recode: true, last_static_inputs: None }
    }

    pub fn update(&mut self, renderer: &ConfigRenderer, inputs: &HudState, scene_changed: bool) -> bool {
        let dynamic = renderer.has_video();
        if !dynamic && !scene_changed && self.last_static_inputs.as_ref()
            .is_some_and(|last| last.same_render_inputs(inputs)) {
            return false;
        }
        renderer.render_into(inputs, &mut self.canvas);
        self.recode = true;
        self.last_static_inputs = (!dynamic).then(|| inputs.clone());
        true
    }

    pub fn canvas(&self) -> &RgbImage {
        &self.canvas
    }

    pub fn packet(&mut self) -> &[u8] {
        let packet = self.packet.get_or_insert_with(|| {
            let mut bytes = vec![0; FRAME_SIZE];
            bytes[..8].copy_from_slice(&FRAME_HEADER);
            bytes[8 + PAYLOAD_SIZE..].copy_from_slice(&FRAME_TRAILER);
            bytes
        });
        if self.recode {
            encode_uyvy_into(&self.canvas, &mut packet[8..8 + PAYLOAD_SIZE]);
            self.recode = false;
        }
        packet
    }
}

/// Wrap a UYVY payload into a complete USB frame.
#[cfg(test)]
pub fn build_frame(payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len(), PAYLOAD_SIZE);
    let mut frame = Vec::with_capacity(FRAME_SIZE);
    frame.extend_from_slice(&FRAME_HEADER);
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&FRAME_TRAILER);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn unchanged_inputs_reuse_the_packet_and_scene_or_values_rebuild_it() {
        let configured = |color| {
            let layout = format!(r##"{{"version":1,"nodes":[{{"id":"p","type":"progress","x":16,"y":16,"width":200,"height":24,"data":"cpu.load","color":"#{color}"}}]}}"##);
            ConfigRenderer::from_editor(crate::config::parse_jsonc(&layout).unwrap().config, "test.jsonc", &Default::default())
        };
        let original = configured("FF0000");
        let next = configured("0000FF");
        let mut inputs = HudState::default();
        let mut cache = FrameCache::new();
        assert!(cache.update(&original, &inputs, false));
        let first = cache.packet().to_vec();
        assert!(!cache.update(&original, &inputs, false));
        assert_eq!(cache.packet(), first);
        let packet_address = cache.packet().as_ptr();
        inputs.cpu_load = Some(50.0);
        assert!(cache.update(&original, &inputs, false));
        let changed = cache.packet().to_vec();
        assert_ne!(changed, first);
        assert_eq!(cache.packet().as_ptr(), packet_address);
        assert_eq!(cache.packet(), build_frame(&encode_uyvy(&original.render(&inputs))));
        assert!(cache.update(&next, &inputs, true));
        assert_ne!(cache.packet(), changed);
        assert_eq!(cache.packet(), build_frame(&encode_uyvy(&next.render(&inputs))));
        assert_eq!(cache.packet().as_ptr(), packet_address);
    }

    #[test]
    fn frame_size_matches_the_protocol() {
        assert_eq!(PAYLOAD_SIZE, 460_800);
        assert_eq!(FRAME_SIZE, 460_816);
    }

    #[test]
    fn frame_header_and_trailer_are_the_verified_bytes() {
        assert_eq!(
            FRAME_HEADER,
            [0xFF, 0x00, 0x00, 0x00, 0x00, 0x1E, 0x01, 0xE0]
        );
        assert_eq!(
            FRAME_TRAILER,
            [0xFF, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn pure_blue_encodes_to_the_bt601_uyvy_bytes() {
        let image = RgbImage::from_pixel(480, 480, Rgb([0, 128, 255]));
        let payload = encode_uyvy(&image);
        assert_eq!(payload.len(), PAYLOAD_SIZE);
        // U=202, Y=105, V=62 for RGB(0,128,255) in BT.601 limited range.
        assert_eq!(&payload[0..4], &[0xCA, 0x69, 0x3E, 0x69]);
    }

    #[test]
    fn build_frame_wraps_the_payload() {
        let image = RgbImage::from_pixel(480, 480, Rgb([255, 0, 0]));
        let payload = encode_uyvy(&image);
        let frame = build_frame(&payload);
        assert_eq!(frame.len(), FRAME_SIZE);
        assert_eq!(&frame[0..8], &FRAME_HEADER);
        assert_eq!(&frame[8..8 + PAYLOAD_SIZE], &payload[..]);
        assert_eq!(&frame[frame.len() - 8..], &FRAME_TRAILER);
    }
}
