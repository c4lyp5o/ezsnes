//! Host output surface for the UI.
//!
//! `Framebuffer` is the flat `0x00RRGGBB` surface the UI is drawn into and the
//! window is blitted from. The NES PPU renders into `frame_rgb` (RGB8 bytes);
//! `from_rgb8` converts one into this surface for the window and for PNG.

pub type Rgb = u32;

#[derive(Clone, Debug)]
pub struct Framebuffer {
    width: usize,
    height: usize,
    pixels: Vec<Rgb>,
}

impl Framebuffer {
    pub fn new(width: usize, height: usize) -> Self {
        assert!(
            width > 0 && height > 0,
            "framebuffer must be non-empty, got {width}x{height}"
        );
        Framebuffer {
            width,
            height,
            pixels: vec![0; width * height],
        }
    }

    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn set_pixel(&mut self, x: usize, y: usize, rgb: Rgb) {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x},{y}) outside {}x{}",
            self.width,
            self.height
        );
        self.pixels[y * self.width + x] = rgb & 0x00ff_ffff;
    }

    #[inline]
    pub fn pixel(&self, x: usize, y: usize) -> Rgb {
        assert!(
            x < self.width && y < self.height,
            "pixel ({x},{y}) outside {}x{}",
            self.width,
            self.height
        );
        self.pixels[y * self.width + x]
    }

    pub fn clear(&mut self, rgb: Rgb) {
        let rgb = rgb & 0x00ff_ffff;
        self.pixels.iter_mut().for_each(|p| *p = rgb);
    }

    /// Fill `[x0, x0+w) x [y0, y0+h)`, clipped to the surface.
    pub fn fill_rect(&mut self, x0: usize, y0: usize, w: usize, h: usize, rgb: Rgb) {
        let rgb = rgb & 0x00ff_ffff;
        let x1 = x0.saturating_add(w).min(self.width);
        let y1 = y0.saturating_add(h).min(self.height);
        for y in y0..y1 {
            let row = y * self.width;
            for x in x0..x1 {
                self.pixels[row + x] = rgb;
            }
        }
    }

    #[inline]
    pub fn as_u32_slice(&self) -> &[Rgb] {
        &self.pixels
    }

    /// The pixels, row by row, for drawing directly.
    #[inline]
    pub fn pixels_mut(&mut self) -> &mut [Rgb] {
        &mut self.pixels
    }

    /// The PPU's RGB8 frame converted to this surface (used by the UI).
    pub fn from_rgb8(rgb8: &[u8], width: usize, height: usize) -> Self {
        assert_eq!(
            rgb8.len(),
            width * height * 3,
            "rgb8 buffer is {} bytes, expected {}",
            rgb8.len(),
            width * height * 3
        );
        let mut fb = Framebuffer::new(width, height);
        for (i, px) in fb.pixels.iter_mut().enumerate() {
            let r = rgb8[i * 3] as u32;
            let g = rgb8[i * 3 + 1] as u32;
            let b = rgb8[i * 3 + 2] as u32;
            *px = (r << 16) | (g << 8) | b;
        }
        fb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_rgb8_packs_the_pixels() {
        let rgb8 = [0x11, 0x22, 0x33, 0xff, 0x00, 0x7f];
        let fb = Framebuffer::from_rgb8(&rgb8, 2, 1);
        assert_eq!(fb.pixel(0, 0), 0x112233);
        assert_eq!(fb.pixel(1, 0), 0xff007f);
    }
}
