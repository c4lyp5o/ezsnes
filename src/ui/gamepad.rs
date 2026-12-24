//! Gamepads with no extra crates: XInput on Windows, evdev
//! (`/dev/input/event*`) on Linux. Elsewhere there are none and the
//! keyboard is the only pad. Every connected pad drives player 1.

use super::pad::PadButtons;

/// All connected gamepads, polled once per window tick.
pub struct Gamepads {
    inner: imp::Pads,
}

impl Gamepads {
    pub fn new() -> Self {
        Self { inner: imp::Pads::new() }
    }

    /// The buttons held on any pad.
    pub fn poll(&mut self) -> PadButtons {
        self.inner.poll()
    }
}

impl Default for Gamepads {
    fn default() -> Self {
        Self::new()
    }
}

/// A stick axis as two directions: past half-way from the centre.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn stick(value: i32, min: i32, max: i32, neg: u16, pos: u16) -> u16 {
    if max <= min {
        return 0;
    }
    let centre = (min as i64 + max as i64) / 2;
    let reach = ((max as i64 - min as i64) / 4).max(1);
    let v = value as i64 - centre;
    if v <= -reach {
        neg
    } else if v >= reach {
        pos
    } else {
        0
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{PadButtons as B, stick};
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const O_NONBLOCK: i32 = 0o4000;
    const EV_KEY: u16 = 1;
    const EV_ABS: u16 = 3;
    const BTN_SOUTH: u16 = 0x130;
    const ABS_Z: u16 = 2;
    const ABS_RX: u16 = 3;
    const ABS_RZ: u16 = 5;
    /// `struct input_event`: a `timeval`, then type, code and value.
    const EVENT_SIZE: usize = 2 * size_of::<usize>() + 8;
    const RESCAN: Duration = Duration::from_secs(3);

    unsafe extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }

    /// One pad's state from its events.
    #[derive(Default)]
    pub(super) struct State {
        keys: u16,
        hat: u16,
        stick: [i32; 2],
        /// (min, max) of ABS_X and ABS_Y.
        range: [(i32, i32); 2],
        /// Analogue triggers: the value and the largest it gets (0 when the
        /// pad has none).
        trigger: [(i32, i32); 2],
        /// The left and top face buttons report each other's codes.
        pub(super) swap_xy: bool,
    }

    impl State {
        pub(super) fn apply(&mut self, kind: u16, code: u16, value: i32) {
            match kind {
                EV_KEY => {
                    let bit = match code {
                        0x130 => B::SOUTH,
                        0x131 => B::EAST,
                        0x133 if self.swap_xy => B::WEST,
                        0x133 => B::NORTH,
                        0x134 if self.swap_xy => B::NORTH,
                        0x134 => B::WEST,
                        0x136 => B::LB,
                        0x137 => B::RB,
                        0x138 => B::LT,
                        0x139 => B::RT,
                        0x13a => B::BACK,
                        0x13b => B::START,
                        0x220 => B::UP,
                        0x221 => B::DOWN,
                        0x222 => B::LEFT,
                        0x223 => B::RIGHT,
                        _ => return,
                    };
                    if value != 0 {
                        self.keys |= bit;
                    } else {
                        self.keys &= !bit;
                    }
                }
                EV_ABS => match code {
                    0 | 1 => self.stick[code as usize] = value,
                    ABS_Z => self.trigger[0].0 = value,
                    ABS_RZ => self.trigger[1].0 = value,
                    // The hat: -1, 0 or 1 per axis.
                    0x10 => {
                        self.hat = (self.hat & !(B::LEFT | B::RIGHT)) | stick(value, -1, 1, B::LEFT, B::RIGHT);
                    }
                    0x11 => {
                        self.hat = (self.hat & !(B::UP | B::DOWN)) | stick(value, -1, 1, B::UP, B::DOWN);
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        #[cfg(test)]
        pub(super) fn with_triggers(max: i32) -> Self {
            Self { trigger: [(0, max); 2], ..Self::default() }
        }

        pub(super) fn buttons(&self) -> u16 {
            let [(x0, x1), (y0, y1)] = self.range;
            let pulled = |(value, max): (i32, i32), bit| if max > 0 && value > max / 2 { bit } else { 0 };
            self.keys
                | pulled(self.trigger[0], B::LT)
                | pulled(self.trigger[1], B::RT)
                | self.hat
                | stick(self.stick[0], x0, x1, B::LEFT, B::RIGHT)
                | stick(self.stick[1], y0, y1, B::UP, B::DOWN)
        }
    }

    struct Dev {
        path: PathBuf,
        file: File,
        state: State,
    }

    pub struct Pads {
        devs: Vec<Dev>,
        scan_at: Instant,
    }

    impl Pads {
        pub fn new() -> Self {
            let mut pads = Self { devs: Vec::new(), scan_at: Instant::now() };
            pads.scan();
            pads
        }

        /// Open event devices that are gamepads and not open yet.
        fn scan(&mut self) {
            self.scan_at = Instant::now();
            let Ok(dir) = std::fs::read_dir("/sys/class/input") else { return };
            for entry in dir.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|n| n.starts_with("event")) else { continue };
                let path = Path::new("/dev/input").join(name);
                if self.devs.iter().any(|d| d.path == path) || !is_gamepad(&entry.path()) {
                    continue;
                }
                let Ok(file) = OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(&path) else {
                    continue;
                };
                let mut state = State::default();
                for axis in 0..2 {
                    state.range[axis] = abs_range(&file, axis as u32).unwrap_or((-32768, 32767));
                    state.stick[axis] = (state.range[axis].0 + state.range[axis].1) / 2;
                }
                // On pads whose right stick is RX/RY, Z and RZ are the
                // triggers; on others they are the right stick itself.
                if abs_range(&file, ABS_RX as u32).is_some() {
                    for (t, axis) in state.trigger.iter_mut().zip([ABS_Z, ABS_RZ]) {
                        t.1 = abs_range(&file, axis as u32).map_or(0, |(_, max)| max);
                    }
                }
                state.swap_xy = names_xy_by_letter(&entry.path());
                self.devs.push(Dev { path, file, state });
            }
        }

        pub fn poll(&mut self) -> B {
            if self.scan_at.elapsed() >= RESCAN {
                self.scan();
            }
            let mut buf = [0u8; EVENT_SIZE * 64];
            self.devs.retain_mut(|dev| loop {
                match dev.file.read(&mut buf) {
                    Ok(0) => return false,
                    Ok(n) => {
                        for ev in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                            let at = EVENT_SIZE - 8;
                            let kind = u16::from_ne_bytes([ev[at], ev[at + 1]]);
                            let code = u16::from_ne_bytes([ev[at + 2], ev[at + 3]]);
                            let value = i32::from_ne_bytes([ev[at + 4], ev[at + 5], ev[at + 6], ev[at + 7]]);
                            dev.state.apply(kind, code, value);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    // Unplugged.
                    Err(_) => return false,
                }
            });
            B(self.devs.iter().fold(0, |b, d| b | d.state.buttons()))
        }
    }

    /// Linux has one code for "X" and "north" and one for "Y" and "west".
    /// The Xbox drivers mean the letters, so there X, the left button, says
    /// north; other drivers mean the positions.
    fn names_xy_by_letter(sys: &Path) -> bool {
        let vendor = std::fs::read_to_string(sys.join("device/id/vendor")).unwrap_or_default();
        let driver = std::fs::read_link(sys.join("device/device/driver")).unwrap_or_default();
        vendor.trim() == "045e" || driver.file_name().is_some_and(|n| n == "xpad")
    }

    /// Whether `/sys/class/input/eventN` reports BTN_SOUTH (BTN_GAMEPAD).
    fn is_gamepad(sys: &Path) -> bool {
        let Ok(text) = std::fs::read_to_string(sys.join("device/capabilities/key")) else { return false };
        // Hex words, most significant first, each as wide as a C long.
        let bits = usize::BITS as usize;
        let word = BTN_SOUTH as usize / bits;
        let words: Vec<&str> = text.split_whitespace().collect();
        let Some(w) = words.len().checked_sub(1 + word).map(|i| words[i]) else { return false };
        u64::from_str_radix(w, 16).is_ok_and(|v| v >> (BTN_SOUTH as usize % bits) & 1 == 1)
    }

    /// EVIOCGABS: an axis's (min, max).
    fn abs_range(file: &File, axis: u32) -> Option<(i32, i32)> {
        let mut info = [0i32; 6];
        let request = (2u32 << 30) | ((size_of::<[i32; 6]>() as u32) << 16) | (u32::from(b'E') << 8) | (0x40 + axis);
        // SAFETY: EVIOCGABS writes one `struct input_absinfo` (six i32s).
        let r = unsafe { ioctl(file.as_raw_fd(), request as std::ffi::c_ulong, info.as_mut_ptr()) };
        (r >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
    }
}

#[cfg(windows)]
mod imp {
    use super::{PadButtons as B, stick};
    use std::ffi::{CStr, c_char, c_void};
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Default)]
    struct XInputState {
        packet: u32,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    }

    type GetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// Asking XInput about an empty slot is slow: look again this often.
    const PROBE: Duration = Duration::from_secs(2);

    pub struct Pads {
        get: Option<GetState>,
        connected: [bool; 4],
        probe_at: Option<Instant>,
    }

    impl Pads {
        pub fn new() -> Self {
            let mut get = None;
            let dlls: [&CStr; 3] = [c"xinput1_4.dll", c"xinput1_3.dll", c"xinput9_1_0.dll"];
            for dll in dlls {
                // SAFETY: NUL-terminated names; a null result means absent.
                unsafe {
                    let module = LoadLibraryA(dll.as_ptr());
                    if module.is_null() {
                        continue;
                    }
                    let f = GetProcAddress(module, c"XInputGetState".as_ptr());
                    if !f.is_null() {
                        get = Some(std::mem::transmute::<*mut c_void, GetState>(f));
                        break;
                    }
                }
            }
            Self { get, connected: [false; 4], probe_at: None }
        }

        pub fn poll(&mut self) -> B {
            let Some(get) = self.get else { return B(0) };
            let probe = self.probe_at.is_none_or(|t| t.elapsed() >= PROBE);
            if probe {
                self.probe_at = Some(Instant::now());
            }
            let mut out = 0;
            for (slot, connected) in self.connected.iter_mut().enumerate() {
                if !*connected && !probe {
                    continue;
                }
                let mut s = XInputState::default();
                // SAFETY: XInputGetState fills one XINPUT_STATE.
                let ok = unsafe { get(slot as u32, &mut s) } == 0;
                *connected = ok;
                if ok {
                    out |= from_xinput(s.buttons, s.lx, s.ly);
                    out |= if s.left_trigger > 127 { B::LT } else { 0 };
                    out |= if s.right_trigger > 127 { B::RT } else { 0 };
                }
            }
            B(out)
        }
    }

    fn from_xinput(buttons: u16, lx: i16, ly: i16) -> u16 {
        let map = [
            (0x0001, B::UP),
            (0x0002, B::DOWN),
            (0x0004, B::LEFT),
            (0x0008, B::RIGHT),
            (0x0010, B::START),
            (0x0020, B::BACK),
            (0x0100, B::LB),
            (0x0200, B::RB),
            (0x1000, B::SOUTH),
            (0x2000, B::EAST),
            (0x4000, B::WEST),
            (0x8000, B::NORTH),
        ];
        let mut out = map.iter().filter(|(x, _)| buttons & x != 0).fold(0, |b, (_, p)| b | p);
        out |= stick(lx as i32, -32768, 32767, B::LEFT, B::RIGHT);
        // XInput's Y axis points up.
        out |= stick(ly as i32, -32768, 32767, B::DOWN, B::UP);
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn xinput_buttons_and_stick() {
            assert_eq!(from_xinput(0x1000 | 0x0010, 0, 0), B::SOUTH | B::START);
            assert_eq!(from_xinput(0, -30000, 30000), B::LEFT | B::UP);
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::PadButtons;

    pub struct Pads;

    impl Pads {
        pub fn new() -> Self {
            Self
        }

        pub fn poll(&mut self) -> PadButtons {
            PadButtons(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the platform's pads and polls them: no pads, no buttons.
    /// `cargo test --features window probe_pads -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe_pads() {
        let mut pads = Gamepads::new();
        for _ in 0..3 {
            println!("pads: {:?}", pads.poll());
        }
    }

    #[test]
    fn sticks_trigger_past_half_way() {
        assert_eq!(stick(0, -32768, 32767, 1, 2), 0);
        assert_eq!(stick(-20000, -32768, 32767, 1, 2), 1);
        assert_eq!(stick(255, 0, 255, 1, 2), 2);
        assert_eq!(stick(128, 0, 255, 1, 2), 0);
        assert_eq!(stick(1, -1, 1, 1, 2), 2, "hat");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_events_update_the_pad() {
        let mut s = imp::State::default();
        s.apply(1, 0x130, 1); // BTN_SOUTH down
        s.apply(3, 0x11, -1); // hat up
        assert_eq!(s.buttons(), PadButtons::SOUTH | PadButtons::UP);
        s.apply(1, 0x130, 0);
        s.apply(3, 0x11, 0);
        assert_eq!(s.buttons(), 0);
        // Triggers, digital and analogue; without a range Z is a stick.
        s.apply(1, 0x138, 1);
        s.apply(3, 5, 255);
        assert_eq!(s.buttons(), PadButtons::LT);
        let mut s = imp::State::with_triggers(255);
        s.apply(3, 5, 200);
        assert_eq!(s.buttons(), PadButtons::RT);
        s.apply(3, 5, 20);
        assert_eq!(s.buttons(), 0);
    }

    /// X on an Xbox pad is the left button, whatever its code is called.
    #[cfg(target_os = "linux")]
    #[test]
    fn xbox_pads_keep_x_on_the_left() {
        for (swap_xy, want) in [(false, PadButtons::NORTH), (true, PadButtons::WEST)] {
            let mut s = imp::State::default();
            s.swap_xy = swap_xy;
            s.apply(1, 0x133, 1);
            assert_eq!(s.buttons(), want);
        }
    }
}
