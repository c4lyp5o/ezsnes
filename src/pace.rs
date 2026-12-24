//! Frame pacing: hold emulation to a frame-rate cap measured against the wall
//! clock, so a cap of 60.0988 runs at the SNES's own speed however often the
//! host loop wakes up.

use std::time::{Duration, Instant};

/// NTSC SNES frame rate: 21,477,272 master clocks a second, 357,366 a frame.
pub const SNES_FPS: f64 = 60.0988;

/// Fast-forward speeds, in the order a speed button steps through them.
pub const SPEEDS: [u32; 4] = [1, 2, 4, 8];

/// The speed after `speed` (8x wraps back to normal).
pub fn next_speed(speed: u32) -> u32 {
    let i = SPEEDS.iter().position(|&s| s == speed).unwrap_or(0);
    SPEEDS[(i + 1) % SPEEDS.len()]
}

/// "normal" or "x4", for menus and messages.
pub fn speed_label(speed: u32) -> String {
    if speed <= 1 { "normal".into() } else { format!("x{speed}") }
}

/// How far behind the pacer may fall before it gives up catching up (after a
/// stall, a menu or a slow host) and starts counting afresh from now.
const MAX_LAG: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
pub struct Pacer {
    /// Frames per second; `None` runs as fast as possible.
    fps: Option<f64>,
    start: Instant,
    frames: u64,
}

impl Pacer {
    /// `fps` of 0 (or below) means uncapped.
    pub fn new(fps: f64) -> Self {
        Self { fps: (fps > 0.0).then_some(fps), start: Instant::now(), frames: 0 }
    }

    pub fn fps(&self) -> Option<f64> {
        self.fps
    }

    /// Change the cap and restart the count from now.
    pub fn set_fps(&mut self, fps: f64) {
        *self = Self::new(fps);
    }

    /// Forget the past: the next frame is due now. Call after a pause.
    pub fn reset(&mut self) {
        self.start = Instant::now();
        self.frames = 0;
    }

    /// Frames that should have run by now and have not (`u64::MAX` uncapped).
    pub fn due(&mut self) -> u64 {
        self.due_at(Instant::now())
    }

    fn due_at(&mut self, now: Instant) -> u64 {
        let Some(fps) = self.fps else { return u64::MAX };
        let target = (now.duration_since(self.start).as_secs_f64() * fps) as u64;
        let behind = target.saturating_sub(self.frames);
        if behind as f64 / fps > MAX_LAG.as_secs_f64() {
            // Too far behind to catch up smoothly: run one frame and rebase.
            self.start = now;
            self.frames = 0;
            return 1;
        }
        behind
    }

    /// Record `n` frames as run.
    pub fn ran(&mut self, n: u64) {
        self.frames += n;
    }

    /// Sleep until the next frame is due (returns at once when uncapped or
    /// already behind).
    pub fn wait(&mut self) {
        let Some(fps) = self.fps else { return };
        let next = self.start + Duration::from_secs_f64((self.frames + 1) as f64 / fps);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_step_up_and_wrap() {
        assert_eq!(next_speed(1), 2);
        assert_eq!(next_speed(2), 4);
        assert_eq!(next_speed(4), 8);
        assert_eq!(next_speed(8), 1);
        assert_eq!(next_speed(3), 2, "an unknown speed starts over");
        assert_eq!(speed_label(1), "normal");
        assert_eq!(speed_label(8), "x8");
    }

    #[test]
    fn counts_frames_due_from_the_wall_clock() {
        let mut p = Pacer::new(60.0);
        let t0 = p.start;
        assert_eq!(p.due_at(t0), 0);
        assert_eq!(p.due_at(t0 + Duration::from_millis(50)), 3);
        p.ran(3);
        assert_eq!(p.due_at(t0 + Duration::from_millis(50)), 0);
        assert_eq!(p.due_at(t0 + Duration::from_millis(100)), 3);
    }

    #[test]
    fn rebases_instead_of_bursting_after_a_stall() {
        let mut p = Pacer::new(60.0);
        let t0 = p.start;
        assert_eq!(p.due_at(t0 + Duration::from_secs(5)), 1);
        p.ran(1);
        assert_eq!(p.due_at(t0 + Duration::from_secs(5)), 0);
    }

    #[test]
    fn zero_means_uncapped() {
        let mut p = Pacer::new(0.0);
        assert_eq!(p.fps(), None);
        assert_eq!(p.due(), u64::MAX);
    }
}
