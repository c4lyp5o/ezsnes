//! Optional window presenter. The default build is GUI-free.

#[cfg(any(feature = "window", test))]
use crate::frame::{HEIGHT, WIDTH};
use crate::machine::Machine;
use crate::video::Filter;

/// Fill the `w`-wide window surface `out` from a frame whose rows are
/// `HIRES_W` apart and `width` (256 or 512) pixels wide. The window keeps its
/// size when a game switches to hi-res or interlace: such a pixel is half as
/// wide or high, and at scale 1 every other one is dropped.
#[cfg(any(feature = "window", test))]
fn scale_frame(frame: &[u32], width: usize, out: &mut [u32], w: usize) {
    let rows = frame.as_chunks::<{ crate::ppu::HIRES_W }>().0;
    let h = out.len() / w;
    for (y, line) in out.chunks_exact_mut(w).enumerate() {
        let row = &rows[y * rows.len() / h];
        for (x, p) in line.iter_mut().enumerate() {
            *p = row[x * width / w];
        }
    }
}

/// Run `frames` frames in a window, capped at `fps` (0 = no cap), shown
/// through `filter`.
pub fn run_window(
    machine: &mut Machine,
    frames: u64,
    scale: u32,
    fps: f64,
    filter: Filter,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        use std::time::{Duration, Instant};
        let w = WIDTH * scale as usize;
        let h = HEIGHT * scale as usize;
        let mut window = minifb::Window::new(
            &format!("ezsnes {}", env!("CARGO_PKG_VERSION")),
            w,
            h,
            minifb::WindowOptions {
                resize: false,
                scale: minifb::Scale::X1,
                ..Default::default()
            },
        )
        .map_err(|e| format!("cannot open window: {e}"))?;
        window.set_target_fps(0);

        let mut pixels = vec![0u32; w * h];
        let mut scaler = crate::video::Scaler::new(filter);
        let period = if fps > 0.0 { Some(Duration::from_secs_f64(1.0 / fps)) } else { None };
        let mut next = Instant::now();
        let mut done = 0u64;
        while window.is_open() && (frames == 0 || done < frames) {
            if let Some(p) = period {
                let now = Instant::now();
                if now < next {
                    std::thread::sleep(next - now);
                }
                next += p;
            }
            // Input: map the keyboard onto the joypad bit layout.
            let mut pad = 0u16;
            for (key, bit) in [
                (minifb::Key::Z, 1 << 0),      // B
                (minifb::Key::X, 1 << 1),      // Y
                (minifb::Key::RightShift, 1 << 2), // Select
                (minifb::Key::Enter, 1 << 3),  // Start
                (minifb::Key::Up, 1 << 4),
                (minifb::Key::Down, 1 << 5),
                (minifb::Key::Left, 1 << 6),
                (minifb::Key::Right, 1 << 7),
                (minifb::Key::A, 1 << 8),
                (minifb::Key::S, 1 << 9),
                (minifb::Key::Q, 1 << 10),     // L
                (minifb::Key::W, 1 << 11),     // R
            ] {
                if window.is_key_down(key) {
                    pad |= bit;
                }
            }
            machine.set_joypad(pad, 0);
            machine.run_frame();
            done += 1;
            if filter == Filter::Nearest {
                scale_frame(machine.frame(), machine.frame_width(), &mut pixels, w);
            } else {
                pixels.copy_from_slice(scaler.run_frame(machine.frame(), machine.frame_width(), scale as usize));
            }
            window
                .update_with_buffer(&pixels, w, h)
                .map_err(|e| format!("window update failed: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (machine, frames, scale, fps, filter);
        Err("this build has no window support; rebuild with `--features window`".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ppu::HIRES_W;

    /// Every frame size fills a window of any scale; hi-res used to run past
    /// the end of it.
    #[test]
    fn both_widths_fill_the_window() {
        let frame: Vec<u32> = (0..HIRES_W * HEIGHT * 2).map(|i| i as u32).collect();
        for scale in 1..=4 {
            let w = WIDTH * scale;
            for (width, height) in [(WIDTH, HEIGHT), (HIRES_W, HEIGHT), (HIRES_W, HEIGHT * 2)] {
                let mut out = vec![u32::MAX; w * HEIGHT * scale];
                scale_frame(&frame[..HIRES_W * height], width, &mut out, w);
                for (i, &p) in out.iter().enumerate() {
                    let (x, y) = (i % w, i / w);
                    let want = y * height / (HEIGHT * scale) * HIRES_W + x * width / w;
                    assert_eq!(p as usize, want, "scale {scale}, width {width}, ({x}, {y})");
                }
            }
        }
    }
}
