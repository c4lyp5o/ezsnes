//! Live sound. The SNES DSP makes 32,040 stereo samples per second of the
//! *game's* time; the sound card takes them by the wall clock. [`Stream`]
//! stands between: below full speed it plays them slower (and so lower),
//! which is easier on the ear than gaps.
//!
//! Windows plays through `cpal`. Linux pipes to the desktop's own player
//! (`pacat`, `pw-cat` or `aplay`), so nothing is linked for it.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

/// Samples per second, of the SNES DSP and of what is played on Linux.
pub const RATE: f64 = 32_040.0;
/// Frames (a left and a right sample) to have in hand: 70 ms. The emulator
/// brings 16 ms at a time.
const TARGET: f64 = 0.070 * RATE;
/// More than this and the oldest go: something held the player up.
const MOST: usize = 4 * TARGET as usize;
/// How hard to steer the playing speed by how full the queue is, at once and
/// in time (per second), and how slowly to look (seconds): one delivery more
/// or less must not be heard as a wobble.
const STEER: f64 = 0.5;
const LEARN: f64 = 0.4;
const SMOOTH: f64 = 0.1;
/// Deliveries never come quite evenly. Steer fully only when the queue is
/// this far off, and by the square less nearer to right: at full speed the
/// pitch then stays within a cent or so.
const FAR: f64 = 0.5;
const GENTLEST: f64 = 0.01;
/// Samples that make up one played, and the points between two samples for
/// which their weights are worked out.
const TAPS: usize = 32;
const PHASES: usize = 256;
/// Without the frame cap the game can run faster than real time.
const FASTEST: f64 = 4.0;

/// The game's samples, played at the speed they come.
pub struct Stream {
    queue: VecDeque<[i16; 2]>,
    /// The frames around the point being played, and how far that is from the
    /// last of the first half to the next.
    near: [[f32; 2]; TAPS],
    at: f64,
    /// Playing speed, 1 is real time.
    speed: f64,
    /// How full the queue is against [`TARGET`], smoothed: 0 is right.
    excess: f64,
    playing: bool,
    /// Seconds since the first sample came, while not playing yet.
    filling: f64,
    /// Rises from 0 at each start, so that it does not click.
    gain: f32,
    /// What was played last. It fades out when the samples stop.
    last: [f32; 2],
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            queue: VecDeque::new(),
            near: [[0.0; 2]; TAPS],
            at: 0.0,
            speed: 1.0,
            excess: 0.0,
            playing: false,
            filling: 0.0,
            gain: 0.0,
            last: [0.0; 2],
        }
    }
}

impl Stream {
    /// Stereo frames (left and right in turn).
    pub fn feed(&mut self, samples: &[i16]) {
        self.queue.extend(samples.as_chunks::<2>().0);
        self.trim();
    }

    /// Mono samples from the SNES DSP, duplicated into left and right.
    pub fn feed_mono(&mut self, samples: &[i16]) {
        self.queue.extend(samples.iter().map(|&s| [s, s]));
        self.trim();
    }

    /// More than [`MOST`] and the oldest go: something held the player up.
    fn trim(&mut self) {
        if self.queue.len() > MOST {
            let old = self.queue.len() - TARGET as usize;
            self.queue.drain(..old);
        }
    }

    /// The game stopped (a menu, another state): forget what is waiting.
    pub fn stop(&mut self) {
        self.queue.clear();
        self.playing = false;
        self.filling = 0.0;
    }

    /// The next frames for a sound card that plays `rate` a second.
    pub fn play(&mut self, out: &mut [[f32; 2]], rate: f64) {
        let time = out.len() as f64 / rate;
        if !self.playing {
            if !self.queue.is_empty() {
                self.filling += time;
            }
            if (self.queue.len() as f64) < TARGET {
                out.iter_mut().for_each(|o| *o = self.fade());
                return;
            }
            // How long that took is how fast they come.
            self.speed = (self.queue.len() as f64 / RATE / self.filling).clamp(0.05, FASTEST);
            self.playing = true;
            (self.filling, self.excess, self.at, self.gain) = (0.0, 0.0, 0.0, 0.0);
            self.near = [[0.0; 2]; TAPS];
        }
        let excess = (self.queue.len() as f64 / TARGET - 1.0).clamp(-1.0, 1.0);
        self.excess += (excess - self.excess) * (time / SMOOTH).min(1.0);
        let force = (self.excess / FAR).powi(2).clamp(GENTLEST, 1.0);
        self.speed = (self.speed + LEARN * force * self.excess * time).clamp(0.05, FASTEST);
        let step = self.speed * (1.0 + STEER * force * self.excess) * RATE / rate;
        for o in out {
            self.at += step;
            while self.at >= 1.0 && self.playing {
                self.at -= 1.0;
                match self.queue.pop_front() {
                    Some(frame) => {
                        self.near.rotate_left(1);
                        self.near[TAPS - 1] = frame.map(|s| f32::from(s) / 32768.0);
                    }
                    None => self.stop(),
                }
            }
            if !self.playing {
                *o = self.fade();
                continue;
            }
            self.gain = (self.gain + 0.004).min(1.0);
            self.last = between(&self.near, self.at).map(|v| self.gain * v);
            *o = self.last;
        }
    }

    fn fade(&mut self) -> [f32; 2] {
        self.last = self.last.map(|v| v * 0.99);
        self.last
    }
}

/// The weights of the samples around each point: a sinc under a Kaiser window,
/// which keeps what the SNES can play and nothing above it. A plain curve
/// through the samples adds tones of its own to anything high.
static WEIGHTS: LazyLock<Vec<[f32; TAPS]>> = LazyLock::new(|| {
    /// The Bessel function that shapes the window.
    fn bessel(x: f64) -> f64 {
        let term = |t: &mut f64, k: i32| {
            *t *= (x / 2.0 / f64::from(k)).powi(2);
            Some(*t)
        };
        1.0 + (1..30).scan(1.0, term).sum::<f64>()
    }
    let half = TAPS as f64 / 2.0;
    let weights = |phase: usize| {
        let at = half - 1.0 + phase as f64 / PHASES as f64;
        let w: [f64; TAPS] = std::array::from_fn(|i| {
            let x = i as f64 - at;
            let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
            sinc * bessel(6.5 * (1.0 - (x / half).powi(2)).max(0.0).sqrt())
        });
        let sum: f64 = w.iter().sum();
        w.map(|w| (w / sum) as f32)
    };
    (0..=PHASES).map(weights).collect()
});

/// The sound `at` (0 to 1) of the way between the middle two of `near`.
fn between(near: &[[f32; 2]; TAPS], at: f64) -> [f32; 2] {
    let at = at * PHASES as f64;
    let phase = (at as usize).min(PHASES - 1);
    let t = (at - phase as f64) as f32;
    let mut out = [0.0; 2];
    for ((frame, a), b) in near.iter().zip(&WEIGHTS[phase]).zip(&WEIGHTS[phase + 1]) {
        let w = a + (b - a) * t;
        out[0] += frame[0] * w;
        out[1] += frame[1] * w;
    }
    out.map(|v| v.clamp(-1.0, 1.0))
}

/// The sound card, playing what it is fed.
pub struct Sound {
    stream: Arc<Mutex<Stream>>,
    /// Why there is no sound, once.
    trouble: Arc<Mutex<Option<String>>>,
    _device: device::Device,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sound {
    pub fn open() -> Result<Self, String> {
        LazyLock::force(&WEIGHTS); // Not while the sound card waits.
        let stream = Arc::new(Mutex::new(Stream::default()));
        let trouble = Arc::new(Mutex::new(None));
        let device = device::Device::open(stream.clone(), trouble.clone())?;
        Ok(Sound {
            stream,
            trouble,
            _device: device,
        })
    }

    pub fn feed(&self, samples: &[i16]) {
        lock(&self.stream).feed(samples);
    }

    pub fn stop(&self) {
        lock(&self.stream).stop();
    }

    pub fn trouble(&self) -> Option<String> {
        lock(&self.trouble).take()
    }
}

#[cfg(not(any(
    target_os = "linux",
    all(windows, feature = "window"),
    all(target_os = "android", feature = "android")
)))]
mod device {
    use super::*;

    pub enum Device {}

    impl Device {
        pub fn open(_: Arc<Mutex<Stream>>, _: Arc<Mutex<Option<String>>>) -> Result<Self, String> {
            Err("not supported on this system".into())
        }
    }
}

#[cfg(target_os = "linux")]
mod device {
    use super::*;
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Players of raw samples from their input, the most usual first.
    const PLAYERS: [(&str, &[&str]); 3] = [
        (
            "pacat",
            &[
                "--playback",
                "--raw",
                "--format=s16le",
                "--rate=32040",
                "--channels=2",
                "--latency-msec=40",
                "--client-name=ezsnes",
            ],
        ),
        (
            "pw-cat",
            &[
                "--playback",
                "--raw",
                "--format=s16",
                "--rate=32040",
                "--channels=2",
                "--latency=40ms",
                "-",
            ],
        ),
        (
            "aplay",
            &[
                "-q",
                "-t",
                "raw",
                "-f",
                "S16_LE",
                "-r",
                "32040",
                "-c",
                "2",
                "--buffer-time=60000",
                "-",
            ],
        ),
    ];
    /// Frames written at a time: 10 ms.
    const BLOCK: usize = 320;
    /// How far ahead of the clock to write. The pipe would take a third of a
    /// second, all of it delay.
    const LEAD: f64 = 0.040;

    pub struct Device {
        quit: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Device {
        pub fn open(
            stream: Arc<Mutex<Stream>>,
            trouble: Arc<Mutex<Option<String>>>,
        ) -> Result<Self, String> {
            let quit = Arc::new(AtomicBool::new(false));
            let stop = quit.clone();
            let thread = std::thread::Builder::new()
                .name("sound".into())
                .spawn(move || {
                    for (name, args) in PLAYERS {
                        let mut player = Command::new(name);
                        player.args(args).stdin(Stdio::piped());
                        player.stdout(Stdio::null()).stderr(Stdio::null());
                        if let Ok(mut child) = player.spawn() {
                            play(&mut child, &stream, &stop);
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                    }
                    let names = PLAYERS.map(|p| p.0).join(", ");
                    *lock(&trouble) = Some(format!("No sound: none of {names} works here"));
                })
                .map_err(|e| e.to_string())?;
            Ok(Device {
                quit,
                thread: Some(thread),
            })
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            self.quit.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Keep the player fed until asked to stop, or it is gone.
    fn play(child: &mut Child, stream: &Mutex<Stream>, quit: &AtomicBool) {
        let Some(mut pipe) = child.stdin.take() else {
            return;
        };
        let mut start = Instant::now();
        let mut sent = 0.0;
        let mut frames = [[0.0; 2]; BLOCK];
        let mut bytes = Vec::with_capacity(4 * BLOCK);
        while !quit.load(Ordering::Relaxed) {
            let ahead = sent / RATE - start.elapsed().as_secs_f64();
            if ahead > LEAD {
                std::thread::sleep(Duration::from_secs_f64(ahead - LEAD));
            } else if ahead < -0.1 {
                // The player or the computer was held up: start afresh.
                (start, sent) = (Instant::now(), 0.0);
            }
            lock(stream).play(&mut frames, RATE);
            bytes.clear();
            for v in frames.as_flattened() {
                bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            }
            if pipe.write_all(&bytes).is_err() {
                return;
            }
            sent += BLOCK as f64;
        }
    }
}

// cpal: WASAPI on Windows, AAudio on Android.
#[cfg(any(all(windows, feature = "window"), all(target_os = "android", feature = "android")))]
mod device {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{FromSample, SampleFormat, SizedSample};

    pub struct Device(#[expect(dead_code, reason = "plays until dropped")] cpal::Stream);

    impl Device {
        pub fn open(
            stream: Arc<Mutex<Stream>>,
            trouble: Arc<Mutex<Option<String>>>,
        ) -> Result<Self, String> {
            let host = cpal::default_host();
            let device = host.default_output_device().ok_or("no sound device")?;
            let config = device.default_output_config().map_err(|e| e.to_string())?;
            let format = config.sample_format();
            let config: cpal::StreamConfig = config.into();
            let out = match format {
                SampleFormat::F32 => start::<f32>(&device, config, stream, trouble),
                SampleFormat::I16 => start::<i16>(&device, config, stream, trouble),
                SampleFormat::I32 => start::<i32>(&device, config, stream, trouble),
                other => return Err(format!("the sound device wants {other} samples")),
            }?;
            Ok(Device(out))
        }
    }

    fn start<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        stream: Arc<Mutex<Stream>>,
        trouble: Arc<Mutex<Option<String>>>,
    ) -> Result<cpal::Stream, String> {
        let channels = usize::from(config.channels);
        let rate = f64::from(config.sample_rate);
        let mut frames = Vec::new();
        let fill = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            frames.resize(out.len() / channels, [0.0; 2]);
            lock(&stream).play(&mut frames, rate);
            for (out, [l, r]) in out.chunks_mut(channels).zip(&frames) {
                match out {
                    [one] => *one = T::from_sample((l + r) / 2.0),
                    [left, right, rest @ ..] => {
                        *left = T::from_sample(*l);
                        *right = T::from_sample(*r);
                        rest.fill(T::EQUILIBRIUM);
                    }
                    [] => {}
                }
            }
        };
        let failed = move |e: cpal::Error| *lock(&trouble) = Some(format!("Sound: {e}"));
        let out = device
            .build_output_stream(config, fill, failed, None)
            .map_err(|e| e.to_string())?;
        out.play().map_err(|e| e.to_string())?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Play a 1 kHz tone made at `speed(second)`, in 16 ms deliveries to a
    /// card that asks for 10 ms at `rate`.
    fn run(seconds: f64, rate: f64, speed: impl Fn(f64) -> f64) -> (Stream, Vec<f32>) {
        let mut s = Stream::default();
        let (mut made, mut due) = (0u64, 0.0);
        let mut out = Vec::new();
        let mut block = vec![[0.0; 2]; (rate / 100.0) as usize];
        let mut fed_at = 0.0;
        for k in 0..(seconds * 100.0) as usize {
            let now = k as f64 / 100.0;
            while fed_at <= now {
                due += 0.016 * RATE * speed(fed_at);
                let mut new = Vec::new();
                while (made as f64) < due {
                    let v = (made as f64 / RATE * 1000.0 * std::f64::consts::TAU).sin();
                    new.extend([(v * 16000.0) as i16; 2]);
                    made += 1;
                }
                s.feed(&new);
                fed_at += 0.016;
            }
            s.play(&mut block, rate);
            out.extend(block.iter().map(|f| f[0]));
        }
        (s, out)
    }

    /// Times it crosses zero upwards: the tone's frequency.
    fn pitch(out: &[f32], rate: f64) -> f64 {
        let ups = out.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        ups as f64 / (out.len() as f64 / rate)
    }

    fn longest_quiet(out: &[f32]) -> usize {
        let loud = |v: &f32| v.abs() > 0.05;
        out.split(loud).map(<[f32]>::len).max().unwrap_or(0)
    }

    #[test]
    fn the_tone_follows_the_speed_without_gaps() {
        for rate in [48_000.0, 32_040.0] {
            for speed in [1.0, 0.73, 0.4, 1.6] {
                let (s, out) = run(8.0, rate, |_| speed);
                let out = &out[(0.5 * rate) as usize..];
                let hz = pitch(out, rate);
                assert!((hz - 1000.0 * speed).abs() < 15.0 * speed, "{speed}: {hz}");
                assert!(longest_quiet(out) < 20, "a gap at {speed}");
                assert!((s.speed - speed).abs() < 0.02, "{speed}: {}", s.speed);
            }
        }
    }

    #[test]
    fn a_change_of_speed_is_followed_without_a_gap() {
        let (s, out) = run(
            8.0,
            RATE,
            |t| if (2.0..5.0).contains(&t) { 0.6 } else { 0.85 },
        );
        assert!(longest_quiet(&out[24_000..]) < 25, "a gap");
        assert!((s.speed - 0.85).abs() < 0.03, "{}", s.speed);
        assert!(
            (s.queue.len() as f64) < 1.6 * TARGET,
            "{} waiting",
            s.queue.len()
        );
    }

    /// The wobble of the playing speed from uneven deliveries.
    #[test]
    fn deliveries_are_not_heard() {
        let (_, out) = run(8.0, RATE, |_| 0.73);
        let tail = &out[out.len() - 96_000..];
        let ups: Vec<usize> = (1..tail.len())
            .filter(|&i| tail[i - 1] < 0.0 && tail[i] >= 0.0)
            .collect();
        // Every tenth of a second or so has the same number of waves.
        let long = ups.windows(74).map(|w| (w[73] - w[0]) as f64);
        let (lo, hi) = long.fold((f64::MAX, 0.0f64), |(a, b), v| (a.min(v), b.max(v)));
        assert!(hi / lo < 1.01, "{lo}..{hi}");
    }

    /// At full speed the pitch holds, however the deliveries fall: here up to
    /// 4 ms late, to a card that takes 20 ms at a time, as phones do.
    #[test]
    fn full_speed_does_not_wobble() {
        // The SNES's own speed, and that of the screens the game follows.
        [60.0988, 60.0, 59.94].into_iter().for_each(steady_at);
    }

    fn steady_at(fps: f64) {
        let mut s = Stream::default();
        let (mut out, mut block) = (Vec::new(), [[0.0; 2]; 960]);
        let (mut made, mut frame, mut next, mut dice) = (0, 0, 0.0, 1u32);
        for k in 0..600 {
            while next <= f64::from(k) * 0.02 {
                frame += 1;
                let time = f64::from(frame) / fps;
                let upto = (time * RATE * fps / 60.0988) as i32;
                let tone = |n| (f64::from(n) / RATE * 1000.0 * std::f64::consts::TAU).sin();
                let new: Vec<i16> = (made..upto).flat_map(|n| [(tone(n) * 16000.0) as i16; 2]).collect();
                s.feed(&new);
                made = upto;
                dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                next = time + 0.004 * f64::from(dice >> 16) / 65536.0;
            }
            s.play(&mut block, 48_000.0);
            out.extend(block.iter().map(|f| f[0]));
        }
        let tail = &out[out.len() - 6 * 48_000..];
        let ups: Vec<f64> = (1..tail.len())
            .filter(|&i| tail[i - 1] < 0.0 && tail[i] >= 0.0)
            .map(|i| i as f64 - f64::from(tail[i] / (tail[i] - tail[i - 1])))
            .collect();
        let long = ups.windows(51).map(|w| w[50] - w[0]);
        let (lo, hi) = long.fold((f64::MAX, 0.0f64), |(a, b), v| (a.min(v), b.max(v)));
        assert!(hi / lo < 1.006, "{fps}: {lo}..{hi}");
        assert!(longest_quiet(tail) < 20, "a gap at {fps}");
        assert!((s.queue.len() as f64 / TARGET - 1.0).abs() < 0.6, "{fps}: {} waiting", s.queue.len());
    }

    /// Between two samples of a high tone is that tone and nothing else.
    #[test]
    fn high_tones_stay_clean() {
        for hz in [1_000.0, 8_000.0, 12_000.0] {
            let tone = |at: f64| (at / RATE * hz * std::f64::consts::TAU).sin() * 0.5;
            for k in 0..500 {
                let near = std::array::from_fn(|i| [tone((k + i) as f64) as f32, 0.0]);
                let at = k as f64 / 500.0;
                let want = tone(k as f64 + (TAPS / 2 - 1) as f64 + at);
                let got = between(&near, at);
                assert!((f64::from(got[0]) - want).abs() < 0.003, "{hz} Hz: {got:?} {want}");
            }
        }
    }

    #[test]
    fn it_ends_and_starts_without_a_click() {
        let (mut s, mut out) = run(1.0, RATE, |_| 1.0);
        s.stop();
        let mut rest = [[0.0; 2]; 4800];
        s.play(&mut rest, RATE);
        out.extend(rest.map(|f| f[0]));
        let jump = out.windows(2).map(|w| (w[1] - w[0]).abs());
        // At 32,040 Hz the tone changes by about 0.09 per sample.
        assert!(jump.fold(0.0, f32::max) < 0.11);
        assert!(rest[4799][0].abs() < 1e-3);
    }

    #[test]
    fn stereo_feed_preserves_channels_and_stop_discards_pending() {
        let mut s = Stream::default();
        s.feed(&[123, -456, 789, -321]);
        assert_eq!(s.queue.pop_front(), Some([123, -456]));
        assert_eq!(s.queue.front(), Some(&[789, -321]));
        s.stop();
        assert!(s.queue.is_empty());
    }

    #[test]
    fn a_held_up_player_does_not_lag_behind_for_good() {
        let mut s = Stream::default();
        s.feed(&vec![0; 2 * 48_000]);
        assert_eq!(s.queue.len(), TARGET as usize);
    }
}
