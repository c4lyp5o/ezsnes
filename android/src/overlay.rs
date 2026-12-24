//! Drawing the screen: the game picture and the touch controls on top of
//! the shared UI framebuffer.

use ezsnes::ui::fb::{Framebuffer, Rgb};
use ezsnes::machine::Button;
use ezsnes::ui::draw;

use crate::layout::{Circle, Layout, Pill};

/// Mix `rgb` over `px` with `alpha` (0-255).
#[inline]
fn blend(px: &mut Rgb, rgb: Rgb, alpha: u32) {
    let mix = |shift: u32| {
        let (s, d) = ((rgb >> shift) & 0xff, (*px >> shift) & 0xff);
        ((s * alpha + d * (255 - alpha)) / 255) << shift
    };
    *px = mix(16) | mix(8) | mix(0);
}

/// A filled, softly edged disc.
pub fn disc(fb: &mut Framebuffer, c: Circle, rgb: Rgb, alpha: u32) {
    capsule(fb, c.x, c.x, c.y, c.r, rgb, alpha);
}

/// Every point within `r` of the line from (`ax`, `y`) to (`bx`, `y`), in
/// one pass so no pixel is blended twice.
fn capsule(fb: &mut Framebuffer, ax: f32, bx: f32, cy: f32, r: f32, rgb: Rgb, alpha: u32) {
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let (x0, x1) = (((ax - r).floor() as i32).max(0), ((bx + r).ceil() as i32).min(w - 1));
    let (y0, y1) = (((cy - r).floor() as i32).max(0), ((cy + r).ceil() as i32).min(h - 1));
    let px = fb.pixels_mut();
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = ((fx - fx.clamp(ax, bx)).hypot(fy - cy) - r).clamp(-1.0, 0.0);
            // d is -1 inside, 0 at the edge: one pixel of anti-aliasing.
            let a = (alpha as f32 * -d) as u32;
            if a > 0 {
                blend(&mut px[(y * w + x) as usize], rgb, a);
            }
        }
    }
}

/// A rounded rectangle with a centred label.
fn pill(fb: &mut Framebuffer, p: Pill, label: &str, lit: bool) {
    let r = p.h as f32 / 2.0;
    // Lit: the accent blue, solid enough for the white label to read.
    let (fill, alpha) = if lit { (0x3a_7b_d5, 220) } else { (0xc8_cc_d8, 70) };
    capsule(fb, p.x as f32 + r, (p.x + p.w as i32) as f32 - r, p.y as f32 + r, r, fill, alpha);
    let scale = if p.h >= 28 { 2 } else { 1 };
    let tw = draw::text_width(label, scale) as i32;
    let th = draw::line_height(scale) as i32;
    draw::text(fb, p.x + (p.w as i32 - tw) / 2, p.y + (p.h as i32 - th) / 2 + scale as i32, label, 0xf4_f6_fa, scale);
}

/// A translucent rectangle (no anti-aliasing needed on straight edges).
fn band(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb, alpha: u32) {
    let fw = fb.width() as i32;
    let fh = fb.height() as i32;
    let px = fb.pixels_mut();
    for yy in y.max(0)..(y + h as i32).min(fh) {
        for xx in x.max(0)..(x + w as i32).min(fw) {
            blend(&mut px[(yy * fw + xx) as usize], rgb, alpha);
        }
    }
}

/// The D-pad: a disc with a cross, the pressed arms lit.
fn dpad(fb: &mut Framebuffer, c: Circle, pressed: u16) {
    disc(fb, c, 0xc8_cc_d8, 45);
    let arm = c.r * 0.34;
    let reach = c.r * 0.86;
    let base = 0xd8_dc_e6;
    // Horizontal and vertical bars of the cross.
    band(fb, (c.x - reach) as i32, (c.y - arm) as i32, (2.0 * reach) as usize, (2.0 * arm) as usize, base, 60);
    band(fb, (c.x - arm) as i32, (c.y - reach) as i32, (2.0 * arm) as usize, (reach - arm) as usize, base, 60);
    band(fb, (c.x - arm) as i32, (c.y + arm) as i32, (2.0 * arm) as usize, (reach - arm) as usize, base, 60);
    let lit = 0xff_ff_ff;
    let arms = [
        (Button::UP, (c.x - arm, c.y - reach, 2.0 * arm, reach - arm)),
        (Button::DOWN, (c.x - arm, c.y + arm, 2.0 * arm, reach - arm)),
        (Button::LEFT, (c.x - reach, c.y - arm, reach - arm, 2.0 * arm)),
        (Button::RIGHT, (c.x + arm, c.y - arm, reach - arm, 2.0 * arm)),
    ];
    for (bit, (x, y, w, h)) in arms {
        if pressed & bit != 0 {
            band(fb, x as i32, y as i32, w as usize, h as usize, lit, 120);
        }
    }
}

/// A round face button with its letter.
fn face(fb: &mut Framebuffer, c: Circle, label: &str, rgb: Rgb, lit: bool) {
    disc(fb, c, rgb, if lit { 235 } else { 120 });
    let scale = ((c.r / 12.0) as usize).clamp(1, 4);
    let tw = draw::text_width(label, scale) as i32;
    let th = (7 * scale) as i32;
    draw::text(fb, c.x as i32 - tw / 2 + scale as i32 / 2, c.y as i32 - th / 2, label, 0xff_ff_ff, scale);
}

/// The touch controls; `speed` is the fast-forward speed (1 = normal).
pub fn controls(fb: &mut Framebuffer, l: &Layout, pressed: u16, speed: u32) {
    dpad(fb, l.dpad, pressed);
    // The console's own button colours.
    face(fb, l.a, "A", 0xe0_4a_3a, pressed & Button::A != 0);
    face(fb, l.b, "B", 0xd8_a0_20, pressed & Button::B != 0);
    face(fb, l.x, "X", 0x3a_6b_d5, pressed & Button::X != 0);
    face(fb, l.y, "Y", 0x2f_96_4c, pressed & Button::Y != 0);
    pill(fb, l.l, "L", pressed & Button::L != 0);
    pill(fb, l.r, "R", pressed & Button::R != 0);
    pill(fb, l.select, "SELECT", pressed & Button::SELECT != 0);
    pill(fb, l.start, "START", pressed & Button::START != 0);
    pill(fb, l.menu, "MENU", false);
    let fast = if speed > 1 { format!(">> x{speed}") } else { ">>".to_string() };
    pill(fb, l.fast, &fast, speed > 1);
}

/// Copy the scaled picture (`w` x `h`) to the layout's game position.
pub fn picture(fb: &mut Framebuffer, l: &Layout, src: &[Rgb], w: usize, h: usize) {
    let (gx, gy) = (l.game.0.max(0) as usize, l.game.1.max(0) as usize);
    let fw = fb.width();
    let rows = h.min(fb.height().saturating_sub(gy));
    let cols = w.min(fw.saturating_sub(gx));
    let px = fb.pixels_mut();
    for y in 0..rows {
        let dst = (gy + y) * fw + gx;
        px[dst..dst + cols].copy_from_slice(&src[y * w..y * w + cols]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disc_covers_its_centre_and_not_its_corners() {
        let mut fb = Framebuffer::new(40, 40);
        disc(&mut fb, Circle { x: 20.0, y: 20.0, r: 10.0 }, 0xff_ff_ff, 255);
        assert_eq!(fb.pixel(20, 20), 0xff_ff_ff);
        assert_eq!(fb.pixel(11, 11), 0);
        assert_eq!(fb.pixel(0, 0), 0);
    }

    #[test]
    fn blending_mixes_by_alpha() {
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_80_00, 255);
        assert_eq!(p, 0xff_80_00);
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_ff_ff, 128);
        assert_eq!(p, 0x80_80_80);
    }

    #[test]
    fn controls_and_picture_draw_on_every_layout() {
        for (w, h) in [(1200, 540), (540, 1200), (1280, 800)] {
            let l = Layout::new(w, h);
            let mut fb = Framebuffer::new(w, h);
            let (pw, ph) = (256 * l.scale, 224 * l.scale);
            picture(&mut fb, &l, &vec![0x12_34_56; pw * ph], pw, ph);
            controls(&mut fb, &l, 0xfff, 8);
            let (gx, gy) = l.game;
            assert_eq!(fb.pixel(gx as usize + pw / 2, gy as usize + ph / 2), 0x12_34_56);
            assert_ne!(fb.pixel(l.a.x as usize, l.a.y as usize), 0);
        }
    }
}
