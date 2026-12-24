//! The present-stage framebuffer and PNG output.
//!
//! Pixels are packed `0x00RRGGBB` and row-major, 256 × 224 (the SNES's
//! standard non-overscan size), or up to 512 × 448 in hi-res and interlace. Keeping this separate from PPU memory makes
//! a PNG dump an exact stand-in for what the window shows.

use std::path::Path;

use crate::video::{Filter, Scaler};

/// Default width (non hi-res); the actual frame is `width` wide.
pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 224;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// 0x00RRGGBB per pixel, row-major, `width` pixels per row.
    pub pixels: Vec<u32>,
    pub width: usize,
    pub number: u64,
}

impl Frame {
    pub fn new(number: u64) -> Self {
        Self { pixels: vec![0; WIDTH * HEIGHT], width: WIDTH, number }
    }

    /// Build a frame from packed pixels of the given width.
    pub fn from_pixels(pixels: Vec<u32>, width: usize, number: u64) -> Self {
        Self { pixels, width, number }
    }

    /// RGB8 bytes, row-major (what PNG wants).
    pub fn rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for &p in &self.pixels {
            out.push((p >> 16) as u8);
            out.push((p >> 8) as u8);
            out.push(p as u8);
        }
        out
    }

    /// [`Frame::write_png`], upscaled through a picture filter.
    pub fn write_filtered_png(&self, path: impl AsRef<Path>, scale: usize, filter: Filter) -> Result<(), String> {
        if filter == Filter::Nearest {
            return self.write_png(path, scale);
        }
        let scale = scale.clamp(1, 8);
        let mut scaler = Scaler::new(filter);
        let height = self.pixels.len() / self.width;
        let pixels = scaler.run(&self.pixels, self.width, height, scale).to_vec();
        write_rgb_png(path.as_ref(), &pixels, self.width * scale)
    }

    /// Write the frame as an RGB PNG (optionally integer-upscaled for viewing).
    pub fn write_png(&self, path: impl AsRef<Path>, scale: usize) -> Result<(), String> {
        let path = path.as_ref();
        // The CLI documents 1-8 times; anything else is clamped to that.
        let scale = scale.clamp(1, 8);
        let fw = self.width;
        let mut out = Vec::with_capacity(self.pixels.len() * scale * scale);
        for row in self.pixels.chunks_exact(fw) {
            for _ in 0..scale {
                out.extend(row.iter().flat_map(|&p| std::iter::repeat_n(p, scale)));
            }
        }
        write_rgb_png(path, &out, fw * scale)
    }
}

/// Write `width`-wide 0x00RRGGBB pixels as an RGB PNG.
fn write_rgb_png(path: &Path, pixels: &[u32], width: usize) -> Result<(), String> {
    let rgb: Vec<u8> = pixels.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let file = std::fs::File::create(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(file, width as u32, (pixels.len() / width) as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("cannot write PNG header: {e}"))?;
    writer
        .write_image_data(&rgb)
        .map_err(|e| format!("cannot write PNG pixels: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_dimensions() {
        let f = Frame::new(0);
        assert_eq!(f.pixels.len(), WIDTH * HEIGHT);
        assert_eq!(f.rgb8().len(), WIDTH * HEIGHT * 3);
    }

    #[test]
    fn dump_scale_is_clamped_to_1_8() {
        let f = Frame::new(0);
        let dir = std::env::temp_dir();
        let small = dir.join(format!("ezsnes-scale-small-{}.png", std::process::id()));
        let big = dir.join(format!("ezsnes-scale-big-{}.png", std::process::id()));
        f.write_png(&small, 0).unwrap();
        f.write_png(&big, 99).unwrap();
        let dims = |p: &std::path::Path| {
            let d = std::fs::read(p).unwrap();
            (u32::from_be_bytes([d[16], d[17], d[18], d[19]]), u32::from_be_bytes([d[20], d[21], d[22], d[23]]))
        };
        assert_eq!(dims(&small), (WIDTH as u32, HEIGHT as u32), "0 clamps to 1x");
        assert_eq!(dims(&big), ((WIDTH * 8) as u32, (HEIGHT * 8) as u32), "99 clamps to 8x");
        std::fs::remove_file(small).ok();
        std::fs::remove_file(big).ok();
    }
}
