//! Drawing helpers for the UI, on the same `Framebuffer` the emulator
//! presents (`0x00RRGGBB` pixels). Everything clips to the buffer.

use super::font::{ADVANCE, GLYPH_H, GLYPH_W, glyph};
use super::fb::{Framebuffer, Rgb};

/// UI palette.
pub mod color {
    use crate::ui::fb::Rgb;
    pub const BG: Rgb = 0x10_14_1c;
    pub const PANEL: Rgb = 0x1c_22_2e;
    pub const BORDER: Rgb = 0x3a_44_58;
    pub const TEXT: Rgb = 0xe6_e9_ef;
    pub const DIM: Rgb = 0x8a_93_a6;
    pub const ACCENT: Rgb = 0x5a_b4_ff;
    pub const SELECT: Rgb = 0x2c_4a_72;
    pub const WARN: Rgb = 0xff_b0_4a;
    pub const REC: Rgb = 0xff_4a_4a;
}

/// Width in pixels of `s` drawn at `scale`.
pub fn text_width(s: &str, scale: usize) -> usize {
    s.chars().count() * ADVANCE * scale
}

/// Line height in pixels at `scale` (glyph plus two rows of spacing).
pub fn line_height(scale: usize) -> usize {
    (GLYPH_H + 3) * scale
}

/// Draw `s` with its top-left at (x, y). Returns the width drawn.
pub fn text(fb: &mut Framebuffer, x: i32, y: i32, s: &str, rgb: Rgb, scale: usize) -> usize {
    let mut cx = x;
    for c in s.chars() {
        let g = glyph(c);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..GLYPH_W {
                if bits & (0x10 >> col) != 0 {
                    fill(
                        fb,
                        cx + (col * scale) as i32,
                        y + (row * scale) as i32,
                        scale,
                        scale,
                        rgb,
                    );
                }
            }
        }
        cx += (ADVANCE * scale) as i32;
    }
    (cx - x) as usize
}

/// `s` truncated with "..." to fit `max_px` at `scale`.
pub fn ellipsize(s: &str, max_px: usize, scale: usize) -> String {
    let max = max_px / (ADVANCE * scale);
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    if max <= 3 {
        return ".".repeat(max);
    }
    // Keep the end of the string: for paths the file name matters most.
    let tail: String = s.chars().skip(n - (max - 3)).collect();
    format!("...{tail}")
}

/// Scale a picture over the whole surface by whole-number factors. `pixels`
/// holds `height` rows, `HIRES_W` apart, of which the first `width` pixels
/// count.
pub fn picture(fb: &mut Framebuffer, pixels: &[Rgb], width: usize, height: usize) {
    let (w, h) = (fb.width(), fb.height());
    let (sx, sy) = (w / width, h / height);
    assert!(sx * width == w && sy * height == h, "{width}x{height} does not divide {w}x{h}");
    let sources = pixels.as_chunks::<{ crate::ppu::HIRES_W }>().0;
    for (block, source) in fb.pixels_mut().chunks_exact_mut(w * sy).zip(sources) {
        // Widen the row once, then copy it down.
        let (first, rest) = block.split_at_mut(w);
        for (out, &p) in first.chunks_exact_mut(sx).zip(&source[..width]) {
            out.fill(p & 0x00ff_ffff);
        }
        for row in rest.chunks_exact_mut(w) {
            row.copy_from_slice(first);
        }
    }
}

/// Fill a clipped rectangle.
pub fn fill(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb) {
    let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
    let x1 = (x + w as i32).clamp(0, fb.width() as i32) as usize;
    let y1 = (y + h as i32).clamp(0, fb.height() as i32) as usize;
    if x0 < x1 && y0 < y1 {
        fb.fill_rect(x0, y0, x1 - x0, y1 - y0, rgb);
    }
}

/// A one-pixel rectangle outline.
pub fn outline(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb) {
    fill(fb, x, y, w, 1, rgb);
    fill(fb, x, y + h as i32 - 1, w, 1, rgb);
    fill(fb, x, y, 1, h, rgb);
    fill(fb, x + w as i32 - 1, y, 1, h, rgb);
}

/// One pixel blended toward `rgb` by `alpha` (0..=255).
#[inline]
pub fn mix(p: Rgb, rgb: Rgb, alpha: u32) -> Rgb {
    let a = alpha.min(255);
    let ch = |s: u32| {
        let (pc, cc) = ((p >> s) & 0xff, (rgb >> s) & 0xff);
        ((pc * (255 - a) + cc * a) / 255) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// Blend a rectangle toward `rgb` by `alpha` (0..=255): a translucent panel
/// over the game picture.
pub fn shade(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb, alpha: u32) {
    let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
    let x1 = (x + w as i32).clamp(0, fb.width() as i32) as usize;
    let y1 = (y + h as i32).clamp(0, fb.height() as i32) as usize;
    for py in y0..y1 {
        for px in x0..x1 {
            fb.set_pixel(px, py, mix(fb.pixel(px, py), rgb, alpha));
        }
    }
}

/// A bordered panel, optionally translucent over what is underneath.
pub fn panel(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, translucent: bool) {
    if translucent {
        shade(fb, x, y, w, h, color::PANEL, 225);
    } else {
        fill(fb, x, y, w, h, color::PANEL);
    }
    outline(fb, x, y, w, h, color::BORDER);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_lights_glyph_pixels_and_clips_at_the_edges() {
        let mut fb = Framebuffer::new(40, 20);
        let w = text(&mut fb, 1, 1, "I", 0xffffff, 1);
        assert_eq!(w, ADVANCE);
        // 'I' row 0 is .###. : columns 1..=3 lit.
        assert_eq!(fb.pixel(1 + 1, 1), 0xffffff);
        assert_eq!(fb.pixel(1, 1), 0);
        // Drawing partly off-buffer must not panic.
        text(&mut fb, 35, 15, "WW", 0xffffff, 2);
        text(&mut fb, -8, -8, "W", 0xffffff, 2);
    }

    #[test]
    fn picture_repeats_each_pixel_and_ignores_the_stride() {
        let stride = crate::ppu::HIRES_W;
        let mut pixels = vec![9; stride * 2];
        pixels[..2].copy_from_slice(&[1, 2]);
        pixels[stride..stride + 2].copy_from_slice(&[3, 4]);
        let mut fb = Framebuffer::new(4, 4);
        picture(&mut fb, &pixels, 2, 2);
        assert_eq!(fb.as_u32_slice(), [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);
    }

    #[test]
    fn ellipsize_keeps_the_tail_and_shade_blends() {
        assert_eq!(ellipsize("abc", 100, 1), "abc");
        let e = ellipsize("/very/long/path/to/game.iso", 12 * ADVANCE, 1);
        assert_eq!(e, ".../game.iso");
        let mut fb = Framebuffer::new(2, 1);
        fb.set_pixel(0, 0, 0xff_ff_ff);
        shade(&mut fb, 0, 0, 1, 1, 0x00_00_00, 255);
        assert_eq!(fb.pixel(0, 0), 0);
    }
}
