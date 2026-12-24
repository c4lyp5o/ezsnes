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

/// How far the game may be from its own speed to match the screen: 0.5%. A
/// 60 Hz screen needs 0.16%, a 59.94 Hz one 0.26%. Once matched, a little more.
const NEAR: f64 = 0.005;
const STILL_NEAR: f64 = 0.008;
/// Refreshes to look at before trusting their rate, and to average over.
const LOOK: u32 = 10;
const AVERAGE: u32 = 64;
/// Without a refresh for this long (nanoseconds), start afresh.
const PAUSE: f64 = 250e6;

/// Follows the screen, when its rate is close to a multiple of the game's:
/// each frame is then shown for the same time, where a clock of our own drops
/// or repeats one every few seconds.
#[derive(Clone, Debug, Default)]
pub struct Refresh {
    /// When the last refresh was, and the time between two (nanoseconds).
    last: Option<i64>,
    period: f64,
    seen: u32,
    /// Refreshes to a frame, while following, and those since the last frame.
    every: Option<u32>,
    since: u32,
}

impl Refresh {
    /// The screen refreshed at `at` nanoseconds. Returns the frames to run
    /// now, or `None` when the game must keep its own time. Refreshes that
    /// were missed count.
    pub fn at(&mut self, at: i64) -> Option<u64> {
        let gap = (at - self.last.replace(at)?) as f64;
        if gap <= 0.0 {
            return self.every.map(|_| 0);
        }
        if gap > PAUSE {
            *self = Refresh { last: Some(at), ..Refresh::default() };
            return None;
        }
        let missed = (gap / self.period).round().max(1.0);
        if (gap / missed / self.period - 1.0).abs() < 0.1 {
            self.seen = (self.seen + 1).min(AVERAGE);
            self.period += (gap / missed - self.period) / f64::from(self.seen);
        } else {
            // The first gap, or the screen changed its rate.
            (self.period, self.seen, self.every, self.since) = (gap, 1, None, 0);
        }
        if self.seen < LOOK {
            return None;
        }
        let frames = 1e9 / self.period / SNES_FPS;
        let every = frames.round();
        let near = if self.every.is_some() { STILL_NEAR } else { NEAR };
        self.every = (every >= 1.0 && (frames / every - 1.0).abs() < near).then_some(every as u32);
        let every = self.every?;
        self.since += missed as u32;
        let due = self.since / every;
        self.since %= every;
        Some(due.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refreshes at `hz`, up to 2% of the time between two early or late, all but those `skip`
    /// names: what [`Refresh::at`] says to each.
    fn refreshes(r: &mut Refresh, from: i64, hz: f64, n: u32, skip: impl Fn(u32) -> bool) -> Vec<Option<u64>> {
        let mut dice = 1u32;
        let mut one = |i: u32| {
            dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let late = (f64::from(dice >> 16) / 65536.0 - 0.5) * 0.04e9 / hz;
            from + (f64::from(i) * 1e9 / hz + late) as i64
        };
        (1..=n).map(|i| (i, one(i))).filter(|&(i, _)| !skip(i)).map(|(_, at)| r.at(at)).collect()
    }

    #[test]
    fn every_frame_is_shown_for_the_same_time() {
        for (hz, every) in [(60.0, 1), (59.94, 1), (60.0988, 1), (120.0, 2), (119.88, 2), (240.0, 4)] {
            let mut r = Refresh::default();
            let said = refreshes(&mut r, 5_000_000_000, hz, 6000, |_| false);
            let start = said.iter().position(Option::is_some).unwrap();
            assert!(start < 40, "{hz}: {start}");
            for (i, due) in said[start..].iter().enumerate() {
                assert_eq!(*due, Some(u64::from(i % every == every - 1)), "{hz} Hz, refresh {i}");
            }
        }
    }

    #[test]
    fn other_screens_leave_the_game_its_own_time() {
        for hz in [50.0, 48.0, 75.0, 90.0, 144.0, 165.0, 61.0, 30.0] {
            let said = refreshes(&mut Refresh::default(), 0, hz, 3000, |_| false);
            assert!(said.iter().all(Option::is_none), "{hz}");
        }
    }

    #[test]
    fn missed_refreshes_and_new_rates_keep_the_speed() {
        // Slow now and then: the frames come later, but they come.
        let mut r = Refresh::default();
        let said = refreshes(&mut r, 0, 60.0, 6000, |i| i > 100 && i % 50 < 2);
        let ran: u64 = said.iter().flatten().sum();
        assert!((5960..=6000).contains(&ran), "{ran}");
        assert_eq!(said.iter().flatten().max(), Some(&3));
        // The same refresh told twice is one.
        assert_eq!(r.at(r.last.unwrap()), Some(0));
        // To 120 Hz and back, as phones do.
        let from = r.last.unwrap();
        for (from, hz) in [(from, 120.0), (from + 10_000_000_000, 60.0)] {
            let ran: u64 = refreshes(&mut r, from, hz, (hz * 10.0) as u32, |_| false).iter().flatten().sum();
            assert!((590..=601).contains(&ran), "{hz}: {ran}");
        }
        // To 90, and there it stops; after a pause it looks again.
        let from = r.last.unwrap();
        assert_eq!(refreshes(&mut r, from, 90.0, 300, |_| false).last(), Some(&None));
        let from = r.last.unwrap() + 1_000_000_000;
        let said = refreshes(&mut r, from, 60.0, 60, |_| false);
        assert_eq!((said[0], said[59]), (None, Some(1)));
        // The pause itself owes no frames.
        assert_eq!(r.at(r.last.unwrap() + 1_000_000_000), None);
    }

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
