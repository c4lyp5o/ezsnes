//! Where everything goes on the screen, and what a touch presses. Plain
//! geometry, so it is tested on the desktop.

use ezsnes::frame::{HEIGHT as SNES_H, WIDTH as SNES_W};
use ezsnes::machine::Button;

/// The canvas is the screen divided by a whole number, so text and
/// controls keep a sensible size and the system scales it up evenly.
const CANVAS_SHORT_SIDE: usize = 540;

/// The canvas size for a `screen_w` x `screen_h` window.
pub fn canvas_size(screen_w: usize, screen_h: usize) -> (usize, usize) {
    let short = screen_w.min(screen_h).max(1);
    let k = (short / CANVAS_SHORT_SIDE).max(1);
    ((screen_w / k).max(SNES_W), (screen_h / k).max(SNES_H))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

impl Circle {
    /// Whether (x, y) is within `reach` radii of the centre.
    fn reaches(&self, x: f32, y: f32, reach: f32) -> bool {
        let (dx, dy) = (x - self.x, y - self.y);
        dx * dx + dy * dy <= (self.r * reach) * (self.r * reach)
    }
}

/// A rounded button: L, R, Select, Start, the menu button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pill {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
}

impl Pill {
    /// Hit test with `slack` extra pixels all round (fingers are blunt).
    fn hit(&self, x: f32, y: f32, slack: f32) -> bool {
        x >= self.x as f32 - slack
            && x < (self.x + self.w as i32) as f32 + slack
            && y >= self.y as f32 - slack
            && y < (self.y + self.h as i32) as f32 + slack
    }
}

/// The screen's arrangement for one canvas size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub canvas: (usize, usize),
    /// The game picture: top-left corner and whole-number scale.
    pub game: (i32, i32),
    pub scale: usize,
    pub dpad: Circle,
    pub a: Circle,
    pub b: Circle,
    pub x: Circle,
    pub y: Circle,
    /// The shoulder buttons.
    pub l: Pill,
    pub r: Pill,
    pub select: Pill,
    pub start: Pill,
    pub menu: Pill,
    /// The speed button: normal, x2, x4, x8.
    pub fast: Pill,
}

impl Layout {
    pub fn new(cw: usize, ch: usize) -> Self {
        let landscape = cw > ch;
        // The picture: as large as fits (whole steps), above the controls
        // in portrait, centred between them in landscape.
        let scale = if landscape {
            (ch / SNES_H).min(cw / SNES_W)
        } else {
            (cw / SNES_W).min(ch / 2 / SNES_H)
        }
        .clamp(1, 8);
        let (gw, gh) = (SNES_W * scale, SNES_H * scale);
        let gx = (cw.saturating_sub(gw) / 2) as i32;
        let gy = if landscape { (ch.saturating_sub(gh) / 2) as i32 } else { 0 };

        // The area the controls sit in.
        let (zx, zy, zw, zh) = if landscape {
            (0.0, 0.0, cw as f32, ch as f32)
        } else {
            (0.0, gh as f32, cw as f32, (ch - gh) as f32)
        };
        let unit = if landscape { zh.min(zw * 0.5) } else { zw.min(zh * 1.6) };
        let mut dpad_r = (unit * 0.2).clamp(40.0, 120.0);
        let mut button_r = (unit * 0.075).clamp(22.0, 50.0);
        if landscape {
            // Keep the controls beside the picture where the sides allow.
            let side = gx as f32;
            dpad_r = dpad_r.min(side / 2.4).max(40.0);
            button_r = button_r.min((side - dpad_r * 0.35) / 5.2).max(22.0);
        }
        let margin = dpad_r * 0.35;

        // The D-pad on the left; on the right A, B, X and Y in a diamond, as
        // on the console's pad, their centres 1.5 radii from its middle.
        let cy = zy + zh * if landscape { 0.6 } else { 0.47 };
        let dpad = Circle { x: zx + margin + dpad_r, y: cy, r: dpad_r };
        let spread = button_r * 1.5;
        let mid = (zx + zw - margin - button_r - spread, cy);
        let at = |dx: f32, dy: f32| Circle { x: mid.0 + dx * spread, y: mid.1 + dy * spread, r: button_r };
        let (a, b, x, y) = (at(1.0, 0.0), at(0.0, 1.0), at(0.0, -1.0), at(-1.0, 0.0));

        let pill_h = (button_r * 0.9) as usize;
        let pill_w = (button_r * 2.6) as usize;
        let (select, start) = if landscape {
            // Under the D-pad and under the A/B pair.
            let y = (zy + zh - margin) as i32 - pill_h as i32;
            let under = |cx: f32| Pill { x: cx as i32 - pill_w as i32 / 2, y, w: pill_w, h: pill_h };
            (under(dpad.x), under(mid.0))
        } else {
            let y = (zy + zh * 0.85) as i32 - pill_h as i32 / 2;
            let middle = (zx + zw * 0.5) as i32;
            let gap = (button_r * 0.5) as i32;
            (
                Pill { x: middle - gap / 2 - pill_w as i32, y, w: pill_w, h: pill_h },
                Pill { x: middle + gap / 2, y, w: pill_w, h: pill_h },
            )
        };
        // Menu top right, speed top left: of the screen in landscape, of the
        // control area in portrait.
        let (left, right, top) = if landscape {
            (margin as i32 / 2, cw as i32 - margin as i32 / 2, margin as i32 / 2)
        } else {
            (zx as i32 + margin as i32 / 2, (zx + zw) as i32 - margin as i32 / 2, zy as i32 + margin as i32 / 2)
        };
        let menu = Pill { x: right - pill_w as i32, y: top, w: pill_w, h: pill_h };
        let fast = Pill { x: left, y: top, w: pill_w, h: pill_h };
        // L and R under them, at the outer edges like the real ones.
        let below = top + (pill_h as f32 * 1.35) as i32;
        let l = Pill { y: below, ..fast };
        let r = Pill { y: below, ..menu };
        Layout { canvas: (cw, ch), game: (gx, gy), scale, dpad, a, b, x, y, l, r, select, start, menu, fast }
    }

    /// The SNES buttons a finger at (x, y) presses.
    pub fn buttons_at(&self, x: f32, y: f32) -> u16 {
        let mut pressed = 0;
        if self.dpad.reaches(x, y, 1.35) {
            let (dx, dy) = (x - self.dpad.x, y - self.dpad.y);
            // A small dead centre; otherwise eight directions, a diagonal
            // when the finger is well off both axes.
            if dx.hypot(dy) > self.dpad.r * 0.18 {
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax > ay * 0.45 {
                    pressed |= if dx > 0.0 { Button::RIGHT } else { Button::LEFT };
                }
                if ay > ax * 0.45 {
                    pressed |= if dy > 0.0 { Button::DOWN } else { Button::UP };
                }
            }
        }
        // Neighbours reach far enough that a finger between them presses both.
        for (c, bit) in [(self.a, Button::A), (self.b, Button::B), (self.x, Button::X), (self.y, Button::Y)] {
            if c.reaches(x, y, 1.3) {
                pressed |= bit;
            }
        }
        let slack = self.a.r * 0.3;
        if self.select.hit(x, y, slack) {
            pressed |= Button::SELECT;
        }
        if self.start.hit(x, y, slack) {
            pressed |= Button::START;
        }
        // L and R sit right under other buttons: no slack, or one touch
        // would do two things.
        if self.l.hit(x, y, 0.0) {
            pressed |= Button::L;
        }
        if self.r.hit(x, y, 0.0) {
            pressed |= Button::R;
        }
        pressed
    }

    /// Whether (x, y) is on the menu button.
    pub fn on_menu(&self, x: f32, y: f32) -> bool {
        self.menu.hit(x, y, self.pill_slack())
    }

    pub fn on_fast(&self, x: f32, y: f32) -> bool {
        self.fast.hit(x, y, self.pill_slack())
    }

    /// Extra reach of the top buttons: up to half the gap to L and R.
    fn pill_slack(&self) -> f32 {
        (self.l.y - self.fast.y - self.fast.h as i32) as f32 / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: [(usize, usize); 2] = [(2400, 1080), (1080, 2400)];

    #[test]
    fn the_canvas_is_the_screen_divided_evenly() {
        assert_eq!(canvas_size(2400, 1080), (1200, 540));
        assert_eq!(canvas_size(1080, 2400), (540, 1200));
        assert_eq!(canvas_size(1280, 800), (1280, 800));
        // Tiny or odd windows still hold one SNES picture.
        assert_eq!(canvas_size(100, 100), (SNES_W, SNES_H));
    }

    #[test]
    fn the_picture_and_controls_fit_and_do_not_overlap() {
        for (w, h) in PHONE.into_iter().chain([(1280, 800), (800, 1280), (2560, 1600)]) {
            let (cw, ch) = canvas_size(w, h);
            let l = Layout::new(cw, ch);
            let (gx, gy) = l.game;
            assert!(gx >= 0 && gy >= 0, "{w}x{h}");
            assert!(gx as usize + SNES_W * l.scale <= cw && gy as usize + SNES_H * l.scale <= ch, "{w}x{h}");
            for c in [l.dpad, l.a, l.b, l.x, l.y] {
                assert!(c.x - c.r >= 0.0 && c.x + c.r <= cw as f32, "{w}x{h} {c:?}");
                assert!(c.y - c.r >= 0.0 && c.y + c.r <= ch as f32, "{w}x{h} {c:?}");
            }
            for p in [l.select, l.start, l.menu, l.fast, l.l, l.r] {
                assert!(p.x >= 0 && p.x as usize + p.w <= cw, "{w}x{h} {p:?}");
                assert!(p.y >= 0 && p.y as usize + p.h <= ch, "{w}x{h} {p:?}");
            }
            // No control lies on another.
            let pill = |p: Pill| (p.x as f32, p.y as f32, (p.x + p.w as i32) as f32, (p.y + p.h as i32) as f32);
            let pills = [l.select, l.start, l.menu, l.fast, l.l, l.r].map(pill);
            let discs = [l.dpad, l.a, l.b, l.x, l.y];
            for (i, p) in pills.iter().enumerate() {
                for q in &pills[i + 1..] {
                    assert!(p.2 <= q.0 || q.2 <= p.0 || p.3 <= q.1 || q.3 <= p.1, "{w}x{h}: {p:?} on {q:?}");
                }
                for c in discs {
                    let near = (c.x - c.x.clamp(p.0, p.2)).hypot(c.y - c.y.clamp(p.1, p.3));
                    assert!(near >= c.r, "{w}x{h}: {p:?} on {c:?}");
                }
            }
            for (i, c) in discs.iter().enumerate() {
                for d in &discs[i + 1..] {
                    assert!((c.x - d.x).hypot(c.y - d.y) >= c.r + d.r, "{w}x{h}: {c:?} on {d:?}");
                }
            }
        }
    }

    #[test]
    fn on_wide_phones_no_control_covers_the_picture() {
        for (w, h) in [(2400, 1080), (1920, 1080), (2340, 1080), (2960, 1440), (1600, 720)] {
            let (cw, ch) = canvas_size(w, h);
            let l = Layout::new(cw, ch);
            let (left, right) = (l.game.0 as f32, (l.game.0 as usize + SNES_W * l.scale) as f32);
            let clear = |x0: f32, x1: f32| x1 <= left || x0 >= right;
            for c in [l.dpad, l.a, l.b, l.x, l.y] {
                assert!(clear(c.x - c.r, c.x + c.r), "{w}x{h} {c:?}");
            }
            for p in [l.select, l.start, l.menu, l.fast, l.l, l.r] {
                assert!(clear(p.x as f32, (p.x + p.w as i32) as f32), "{w}x{h} {p:?}");
            }
        }
    }

    #[test]
    fn touches_press_the_right_buttons() {
        for (w, h) in PHONE {
            let (cw, ch) = canvas_size(w, h);
            let l = Layout::new(cw, ch);
            let d = l.dpad;
            assert_eq!(l.buttons_at(d.x, d.y), 0, "dead centre");
            assert_eq!(l.buttons_at(d.x + d.r * 0.8, d.y), Button::RIGHT);
            assert_eq!(l.buttons_at(d.x, d.y - d.r * 0.8), Button::UP);
            assert_eq!(l.buttons_at(d.x - d.r * 0.6, d.y + d.r * 0.6), Button::LEFT | Button::DOWN);
            assert_eq!(l.buttons_at(l.a.x, l.a.y), Button::A);
            assert_eq!(l.buttons_at(l.b.x, l.b.y), Button::B);
            assert_eq!(l.buttons_at(l.x.x, l.x.y), Button::X);
            assert_eq!(l.buttons_at(l.y.x, l.y.y), Button::Y);
            for (p, bit) in [(l.l, Button::L), (l.r, Button::R)] {
                let (x, y) = ((p.x + p.w as i32 / 2) as f32, (p.y + p.h as i32 / 2) as f32);
                assert_eq!(l.buttons_at(x, y), bit);
                assert!(!l.on_menu(x, y) && !l.on_fast(x, y));
            }
            let (mx, my) = ((l.a.x + l.b.x) / 2.0, (l.a.y + l.b.y) / 2.0);
            assert_eq!(l.buttons_at(mx, my), Button::A | Button::B, "between A and B");
            let s = l.start;
            assert_eq!(l.buttons_at((s.x + 4) as f32, (s.y + 4) as f32), Button::START);
            assert!(l.on_menu((l.menu.x + 2) as f32, (l.menu.y + 2) as f32));
            // The middle of the picture presses nothing.
            let (gx, gy) = l.game;
            let mid = (gx as f32 + (SNES_W * l.scale) as f32 / 2.0, gy as f32 + (SNES_H * l.scale) as f32 / 2.0);
            assert_eq!(l.buttons_at(mid.0, mid.1), 0);
        }
    }
}
