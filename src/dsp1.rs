//! The DSP-1 cartridge chip, a maths helper: it multiplies, rotates and
//! projects for games with a 3D view, such as Super Mario Kart and Pilotwings.
//!
//! The real chip is a signal processor with its own program. That program is
//! not here: these are the documented commands, written from what they
//! compute. Where the chip rounds, clips or has a sign of its own, so does
//! this, because games are tuned to it. It answers at once, where the real
//! one makes the CPU wait for the ready bit.
//!
//! Angles are 16 bits for a full turn. Most numbers are fractions of 32768.

use std::sync::LazyLock;

/// 32768 * sin of 0..512 256ths of a turn.
static SINE: LazyLock<[i32; 512]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let turn = i as f64 * std::f64::consts::PI / 128.0;
        ((32768.0 * turn.sin()) as i32).min(32767)
    })
});

/// a * b as fractions, rounded down.
fn mul(a: i32, b: i32) -> i32 {
    (a * b) >> 15
}

/// The rest of an angle after its upper byte, in radians as a fraction.
fn fine(angle: i32) -> i32 {
    (angle & 0xFF) * 31416 / 10000
}

fn sin(angle: i16) -> i32 {
    match angle as i32 {
        -32768 => 0,
        a if a < 0 => -sin(-angle),
        a => {
            let i = (a >> 8) as usize;
            (SINE[i] + mul(fine(a), SINE[i + 64])).min(32767)
        }
    }
}

fn cos(angle: i16) -> i32 {
    if angle == -32768 {
        return -32768;
    }
    let a = (angle as i32).abs();
    let i = (a >> 8) as usize;
    let v = SINE[i + 64] - mul(fine(a), SINE[i]);
    if v < -32768 { -32767 } else { v }
}

/// Round down and clip to 16 bits.
fn clip(v: f64) -> i16 {
    v.floor() as i16
}

/// 1 / (a * 2^exp), as a fraction and an exponent.
fn inverse(a: i16, exp: i16) -> [i16; 2] {
    if a == 0 {
        return [0x7FFF, 0x2F];
    }
    let shift = (a as i32).abs().min(0x7FFF).leading_zeros() as i32 - 17;
    let m = (a as i32).abs().min(0x7FFF) << shift;
    let exp = exp.wrapping_sub(shift as i16);
    if m == 0x4000 {
        return if a > 0 { [0x7FFF, 1i16.wrapping_sub(exp)] } else { [-0x4000, 2i16.wrapping_sub(exp)] };
    }
    // A first guess from the upper bits, then two rounds of Newton's method.
    let near = m & !0x7F;
    let mut x = ((1 << 30) / near + 1) >> 1;
    for _ in 0..2 {
        x = (x + mul(-x, mul(m, x))) << 1;
    }
    [(x * (a as i32).signum()) as i16, 1i16.wrapping_sub(exp)]
}

/// The length of a vector: a square root, interpolated between 64 points.
fn length(v: [i16; 3]) -> i16 {
    let square = v.iter().map(|&n| (n as i32 * n as i32) as u32).fold(0u32, u32::wrapping_add);
    if square == 0 {
        return 0;
    }
    // Longer than the chip can count.
    if square >> 31 != 0 {
        return 0x7FFF;
    }
    let shift = square.leading_zeros() - 1;
    let m = ((square << shift) >> 16) as i32;
    let (m, half) = if shift % 2 == 0 { (m >> 1, shift as i32 / 2 - 1) } else { (m, shift as i32 / 2) };
    let point = |i: i32| (32767.0 * (i as f64 / 64.0).sqrt()) as i32;
    let (a, b) = (point(m >> 9), point((m >> 9) + 1));
    let root = a + (((b - a) * (m & 0x1FF)) >> 9);
    (if half < 0 { root << 1 } else { root >> half }).min(0x7FFF) as i16
}

/// Turn (x, y) by an angle.
fn turn(angle: i16, x: i16, y: i16) -> [i16; 2] {
    let (s, c, x, y) = (sin(angle), cos(angle), x as i32, y as i32);
    [(mul(y, s) + mul(x, c)) as i16, (mul(y, c) - mul(x, s)) as i16]
}

/// The rotation about Z, then Y, then X, scaled by `m` / 2.
fn attitude(m: i16, z: i16, y: i16, x: i16) -> [[i16; 3]; 3] {
    let (sz, cz, sy, cy, sx, cx) = (sin(z), cos(z), sin(y), cos(y), sin(x), cos(x));
    let p = |factors: &[i32]| factors.iter().fold(m as i32 >> 1, |a, &b| mul(a, b));
    [
        [p(&[cz, cy]), p(&[cz, sx, sy]) + p(&[sz, cx]), p(&[sz, sx]) - p(&[cz, cx, sy])],
        [-p(&[sz, cy]), p(&[cz, cx]) - p(&[sz, sx, sy]), p(&[cz, sx]) + p(&[sz, cx, sy])],
        [p(&[sy]), -p(&[sx, cy]), p(&[cx, cy])],
    ]
    .map(|row| row.map(|v| v as i16))
}

/// The flattest view the chip can draw, by the number of bits in the eye's
/// height: beyond it, the picture moves up or down instead.
const FLATTEST: [i16; 17] = [
    14560, 14560, 14557, 14554, 14551, 14548, 14544, 14542, 14538, 14535, 14532, 14528, 14526,
    14522, 14519, 14516, 14516,
];

/// The view set by command 02: an eye looking at a screen, over the ground at
/// height 0. Positions are whole numbers, as in the chip.
#[derive(Clone, Copy, Debug, Default)]
struct Camera {
    /// Eye to screen distance, and the part of it along the ground.
    screen: f64,
    level: i32,
    eye: [i32; 3],
    /// From the screen to the eye.
    back: [i32; 3],
    /// Sine and cosine of the direction, and of the tilt.
    aim: (i32, i32),
    tilt: (i32, i32),
    /// The tilt within the chip's limit.
    drawn: (i32, i32),
    /// How much longer than wide a dot is on the ground.
    steep: f64,
    /// The ground at the centre of the screen.
    centre: [i32; 2],
    /// How far the limit moves the picture.
    offset: f64,
}

const ONE: f64 = 32768.0;

impl Camera {
    fn new([fx, fy, fz, eye, screen, aim, tilt]: [i16; 7]) -> Self {
        let (sa, ca, st, ct) = (sin(aim), cos(aim), sin(tilt), cos(tilt));
        let back = [mul(st, -sa), mul(st, ca), mul(ct, 0x7FFF)];
        let at = |i: usize, focus: i16| (focus as i32 + mul(eye as i32, back[i])) as i16 as i32;
        let eye = [at(0, fx), at(1, fy), at(2, fz)];
        let limit = FLATTEST[(32 - eye[2].abs().leading_zeros()) as usize];
        let drawn = tilt.clamp(-limit, limit);
        let over = tilt.wrapping_sub(drawn);
        let (so, co) = (sin(over) as f64 / ONE, cos(over) as f64 / ONE);
        let (sd, cd) = (sin(drawn), cos(drawn));
        let ground = (eye[2] as f64 * sd as f64 / cd as f64).floor();
        let along = |v: i32| (ground * v as f64 / ONE).floor() as i32;
        Self {
            screen: screen as f64,
            level: (screen as f64 * cd as f64 / ONE / co).floor() as i32,
            eye,
            back,
            aim: (sa, ca),
            tilt: (st, ct),
            drawn: (sd, cd),
            steep: ONE / cd as f64 * co,
            centre: [eye[0] + along(sa), eye[1] - along(ca)],
            offset: (screen as f64 * so / co).round(),
        }
    }

    /// Vertical offset, the row of the horizon, and the centre.
    fn parameters(&self) -> [i16; 4] {
        let horizon = match self.drawn.0 {
            0 => -32767,
            s => clip(-self.level as f64 * ONE / s as f64).max(-32767),
        };
        [self.offset as i16, horizon, clip(self.centre[0] as f64), clip(self.centre[1] as f64)]
    }

    /// Ground units per dot on screen row `v`, across and down, in 256ths.
    fn scale(&self, v: i16) -> (f64, f64) {
        let depth = self.level + mul(v as i32, self.tilt.0);
        let across = self.eye[2] as f64 * 256.0 / if depth == 0 { 1e-6 } else { depth as f64 };
        let limit = |v: f64| v.clamp(-ONE, ONE - 1.0);
        (limit(across), limit(across * self.steep))
    }

    /// The Mode 7 matrix for screen row `v`.
    fn row(&self, v: i16) -> [i16; 4] {
        let (s, c) = (self.aim.0 as f64 / ONE, self.aim.1 as f64 / ONE);
        let (across, down) = self.scale(v);
        [across * c, -down * s, across * s, down * c].map(clip)
    }

    /// The ground under a point on the screen, given as signed bytes. The
    /// sign of `h`'s part of Y is not the matrix's, but it is the chip's.
    fn ground(&self, h: i16, v: i16) -> [i16; 2] {
        let (s, c) = (self.aim.0 as f64 / ONE, self.aim.1 as f64 / ONE);
        let (across, down) = self.scale(v);
        let (across, down) = (h as i8 as f64 * across / 256.0, v as i8 as f64 * down / 256.0);
        [
            clip(self.centre[0] as f64 + (across * c).floor() + (-down * s).floor()),
            clip(self.centre[1] as f64 - (across * s).floor() - (-down * c).floor()),
        ]
    }

    /// Where a point in space is on the screen, and its size (256 = as is).
    fn project(&self, point: [i16; 3]) -> [i16; 3] {
        let [x, y, z]: [i64; 3] = std::array::from_fn(|i| (point[i] as i32 - self.eye[i]) as i64);
        let depth = -(x * self.back[0] as i64 + y * self.back[1] as i64 + z * self.back[2] as i64);
        let size = self.screen * ONE / if depth == 0 { 1e-6 } else { depth as f64 };
        let ((sa, ca), (st, ct)) = (self.aim, self.tilt);
        let h = x * ca as i64 + y * sa as i64;
        let v = y * mul(ct, ca) as i64 - x * mul(ct, sa) as i64 - z * st as i64;
        [clip(size * h as f64 / ONE), clip(size * v as f64 / ONE), clip(size * 256.0)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Command,
    Input,
    Output,
}

/// How many words command `op` takes and gives.
fn words(op: u8) -> (usize, usize) {
    match op {
        0x00 | 0x20 => (2, 1),
        0x10 | 0x04 | 0x0E => (2, 2),
        0x08 | 0x0C => (3, 2),
        0x18 | 0x38 => (4, 1),
        0x28 | 0x0B | 0x1B | 0x2B => (3, 1),
        0x1C | 0x14 => (6, 3),
        0x01 | 0x11 | 0x21 => (4, 0),
        0x03 | 0x13 | 0x23 | 0x0D | 0x1D | 0x2D | 0x06 => (3, 3),
        0x02 => (7, 4),
        0x0A => (1, 4),
        0x1F => (1, 1024),
        _ => (1, 1),
    }
}

/// The command a byte stands for: many have more than one number.
fn decode(byte: u8) -> u8 {
    match byte {
        0x05 | 0x31 | 0x35 => 0x01,
        0x15 => 0x11,
        0x25 => 0x21,
        0x12 | 0x22 | 0x32 => 0x02,
        0x33 => 0x03,
        0x24 => 0x04,
        0x16 | 0x26 | 0x36 => 0x06,
        0x07 => 0x0F,
        0x09 | 0x39 | 0x3D => 0x0D,
        0x19 => 0x1D,
        0x29 => 0x2D,
        0x1A | 0x2A | 0x3A => 0x0A,
        0x3B => 0x0B,
        0x2C => 0x0C,
        0x1E | 0x2E | 0x3E => 0x0E,
        0x30 => 0x10,
        0x34 => 0x14,
        0x17 | 0x37 | 0x3F => 0x1F,
        0x3C => 0x1C,
        0x27 => 0x2F,
        _ => byte,
    }
}

#[derive(Clone, Debug)]
pub struct Dsp1 {
    phase: Phase,
    command: u8,
    /// The data register, and whether its high byte is next.
    data: u16,
    high: bool,
    /// Words done in this phase.
    count: usize,
    input: [i16; 7],
    output: [i16; 4],
    /// The rotations of commands 01, 11 and 21.
    attitudes: [[[i16; 3]; 3]; 3],
    /// What command 02 was given, and the view it makes.
    view: [i16; 7],
    camera: Camera,
}

impl Default for Dsp1 {
    fn default() -> Self {
        let view = [0; 7];
        Self {
            phase: Phase::Command,
            command: 0,
            data: 0x80,
            high: false,
            count: 0,
            input: [0; 7],
            output: [0; 4],
            attitudes: [[[0; 3]; 3]; 3],
            view,
            camera: Camera::new(view),
        }
    }
}

impl Dsp1 {
    /// The status register: ready, and which half of a word is next.
    pub fn status(&self) -> u8 {
        match self.phase {
            Phase::Command => 0x84,
            _ => 0x80 | (self.high as u8) << 4,
        }
    }

    pub fn read(&mut self) -> u8 {
        if self.phase == Phase::Command {
            return 0x80;
        }
        let value = self.data.to_le_bytes()[self.high as usize];
        self.step();
        value
    }

    pub fn write(&mut self, value: u8) {
        if self.phase == Phase::Command {
            if value < 0x40 {
                self.command = decode(value);
                self.phase = Phase::Input;
                self.count = 0;
            }
            return;
        }
        let mut bytes = self.data.to_le_bytes();
        bytes[self.high as usize] = value;
        self.data = u16::from_le_bytes(bytes);
        self.step();
    }

    /// A byte went through the data register, in either direction.
    fn step(&mut self) {
        self.high = !self.high;
        if self.high {
            return;
        }
        let (inputs, outputs) = words(self.command);
        if self.phase == Phase::Input {
            self.input[self.count] = self.data as i16;
            self.count += 1;
            if self.count < inputs {
                return;
            }
            self.count = 0;
            self.run();
            self.phase = if outputs == 0 { Phase::Command } else { Phase::Output };
        } else {
            self.count += 1;
            if self.count == outputs {
                self.count = 0;
                // The matrix command goes on with the next row until it is
                // sent $8000.
                if self.command == 0x0A && self.data != 0x8000 {
                    self.input[0] = self.input[0].wrapping_add(1);
                    self.run();
                } else {
                    self.phase = Phase::Command;
                }
            }
        }
        self.data = match self.phase {
            Phase::Command => 0x80,
            _ => self.output.get(self.count).map_or(0, |&v| v as u16),
        };
    }

    fn run(&mut self) {
        let [a, b, c, d, e, f, _] = self.input;
        let wide = |v: i16| v as i32;
        let v = [a, b, c].map(wide);
        let which = (self.command >> 4) as usize;
        let squares = |v: &[i32]| v.iter().fold(0i32, |sum, n| sum.wrapping_add(n * n));
        let mut out = [0i16; 4];
        match self.command {
            0x00 => out[0] = mul(v[0], v[1]) as i16,
            0x20 => out[0] = (mul(v[0], v[1]) + 1) as i16,
            0x10 => out[..2].copy_from_slice(&inverse(a, b)),
            0x04 => out[..2].copy_from_slice(&[mul(sin(a), v[1]) as i16, mul(cos(a), v[1]) as i16]),
            0x08 => {
                let r = squares(&v).wrapping_mul(2);
                out[..2].copy_from_slice(&[r as i16, (r >> 16) as i16]);
            }
            0x18 | 0x38 => {
                let r = squares(&v).wrapping_sub(wide(d) * wide(d)) >> 15;
                out[0] = (r + (self.command >> 5) as i32) as i16;
            }
            0x28 => out[0] = length([a, b, c]),
            0x0C => out[..2].copy_from_slice(&turn(a, b, c)),
            0x1C => {
                let [x, y] = turn(a, d, e);
                let [z, x] = turn(b, f, x);
                let [y, z] = turn(c, y, z);
                out[..3].copy_from_slice(&[x, y, z]);
            }
            0x14 => out[..3].copy_from_slice(&Self::gyrate(self.input)),
            0x01 | 0x11 | 0x21 => self.attitudes[which] = attitude(a, b, c, d),
            0x03 | 0x13 | 0x23 => {
                let m = &self.attitudes[which];
                for (out, row) in out.iter_mut().zip(m) {
                    *out = (0..3).map(|i| mul(wide(row[i]), v[i])).sum::<i32>() as i16;
                }
            }
            0x0D | 0x1D | 0x2D => {
                let m = &self.attitudes[which];
                for (j, out) in out[..3].iter_mut().enumerate() {
                    *out = (0..3).map(|i| mul(wide(m[i][j]), v[i])).sum::<i32>() as i16;
                }
            }
            0x0B | 0x1B | 0x2B => {
                let m = &self.attitudes[which];
                let sum = (0..3).fold(0i32, |sum, i| sum.wrapping_add(wide(m[i][0]) * v[i]));
                out[0] = (sum >> 15) as i16;
            }
            0x02 => {
                self.view = self.input;
                self.camera = Camera::new(self.view);
                out = self.camera.parameters();
            }
            0x0A => out = self.camera.row(a),
            0x0E => out[..2].copy_from_slice(&self.camera.ground(a, b)),
            0x06 => out[..3].copy_from_slice(&self.camera.project([a, b, c])),
            0x2F => out[0] = 0x0101, // the last version of the chip, DSP-1B
            // The memory test passes. Nobody needs the ROM dump.
            _ => {}
        }
        self.output = out;
    }

    /// Command 14: how an attitude (Z, X, Y angles) changes when its owner
    /// turns by `up`, `forward` and `left` about its own axes.
    fn gyrate([z, x, y, up, forward, left, _]: [i16; 7]) -> [i16; 3] {
        let (sy, cy) = (sin(y), cos(y));
        let (up, forward) = (up as i32, forward as i32);
        let secant = ONE / if cos(x) == 0 { 1e-6 } else { cos(x) as f64 };
        let across = (up * cy).wrapping_sub(forward * sy) as f64 / ONE * secant;
        // The chip adds here, where the geometry has another minus.
        let along = (up * cy).wrapping_add(forward * sy) as f64 / ONE * secant;
        [
            z.wrapping_add(clip(across)),
            x.wrapping_add((mul(up, sy) + mul(forward, cy)) as i16),
            y.wrapping_add(clip(-along * sin(x) as f64 / ONE)).wrapping_add(left),
        ]
    }

    pub fn save(&self, w: &mut crate::state::Writer) {
        w.u8(self.phase as u8);
        w.u8(self.command);
        w.u16(self.data);
        w.bool(self.high);
        w.u16(self.count as u16);
        let words = self.input.iter().chain(&self.output).chain(&self.view);
        for &v in words.chain(self.attitudes.as_flattened().as_flattened()) {
            w.u16(v as u16);
        }
    }

    pub fn load(&mut self, r: &mut crate::state::Reader) -> Result<(), String> {
        let phase = match r.u8()? {
            0 => Phase::Command,
            1 => Phase::Input,
            2 => Phase::Output,
            _ => return Err("damaged DSP-1 state".into()),
        };
        let (command, data, high) = (decode(r.u8()? & 0x3F), r.u16()?, r.bool()?);
        let count = r.u16()? as usize;
        let (inputs, outputs) = words(command);
        if (phase == Phase::Input && count >= inputs) || (phase == Phase::Output && count >= outputs) {
            return Err("damaged DSP-1 state".into());
        }
        (self.phase, self.command, self.data, self.high, self.count) = (phase, command, data, high, count);
        let words = self.input.iter_mut().chain(&mut self.output).chain(&mut self.view);
        for v in words.chain(self.attitudes.as_flattened_mut().as_flattened_mut()) {
            *v = r.u16()? as i16;
        }
        self.camera = Camera::new(self.view);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(chip: &mut Dsp1, command: u8, inputs: &[i16]) {
        chip.write(command);
        for v in inputs {
            for b in v.to_le_bytes() {
                chip.write(b);
            }
        }
    }

    fn word(chip: &mut Dsp1) -> i16 {
        i16::from_le_bytes([chip.read(), chip.read()])
    }

    fn ask<const N: usize>(chip: &mut Dsp1, command: u8, inputs: &[i16]) -> [i16; N] {
        send(chip, command, inputs);
        let out = std::array::from_fn(|_| word(chip));
        assert_eq!(chip.status(), 0x84, "command {command:02X} is done");
        out
    }

    #[test]
    fn arithmetic() {
        let chip = &mut Dsp1::default();
        assert_eq!(ask(chip, 0x00, &[0x4000, 0x4000]), [0x2000]);
        assert_eq!(ask(chip, 0x20, &[0x4000, -0x4000]), [-0x1FFF]);
        // 1 / 3 = 0.6667 * 2^-1, of 3 = 0.75 * 2^2.
        assert_eq!(ask(chip, 0x10, &[0x6000, 2]), [0x5556, -1]);
        assert_eq!(ask(chip, 0x10, &[0, 0]), [0x7FFF, 0x2F]);
        assert_eq!(ask(chip, 0x04, &[0x2000, 10000]), [7070, 7070]);
        assert_eq!(ask(chip, 0x04, &[-0x4000, 10000]), [-10000, 0]);
        assert_eq!(ask(chip, 0x08, &[300, 400, 0]), [-24288, 7], "2 * 250000 is $7A120");
        assert_eq!(ask(chip, 0x18, &[3000, 4000, 0, 0]), [(25_000_000 >> 15) as i16]);
        assert_eq!(ask(chip, 0x28, &[0, 0, 0]), [0]);
        let [far] = ask(chip, 0x28, &[3000, -4000, 12000]);
        assert!((12995..=13000).contains(&far), "{far}");
    }

    /// A quarter turn about Z sends X to -Y, and the other way back.
    #[test]
    fn rotation() {
        let chip = &mut Dsp1::default();
        // Everything is rounded down.
        assert_eq!(ask(chip, 0x0C, &[0x4000, -1000, 0]), [0, 1000]);
        assert_eq!(ask(chip, 0x1C, &[0x4000, 0, 0, -1000, 0, 5]), [0, 999, 3]);
        for set in [0x01, 0x11, 0x21] {
            send(chip, set, &[0x7FFF, 0x4000, 0, 0]);
            assert_eq!(chip.status(), 0x84, "nothing to read");
            let there: [i16; 3] = ask(chip, set + 2, &[8000, 0, 0]);
            assert!(there[1].abs_diff(-4000) < 4 && there[0].abs() < 2, "{there:?}");
            let back: [i16; 3] = ask(chip, set + 12, &there);
            assert!(back[0].abs_diff(2000) < 4 && back[1].abs() < 2, "{back:?}");
        }
    }

    /// An eye 500 above the ground looks straight ahead and 45 degrees down,
    /// at a screen 256 away: everything follows from the triangle.
    #[test]
    fn the_view_is_a_projection() {
        let chip = &mut Dsp1::default();
        let near = |got: i16, want: i32| assert!((got as i32 - want).abs() <= 3, "{got}, not {want}");
        let view: [i16; 4] = ask(chip, 0x02, &[0, 0, 0, 707, 256, 0, 0x2000]);
        assert_eq!(view[..2], [0, -256], "the horizon is 45 degrees up");
        near(view[2], 0);
        near(view[3], 0);
        // The middle of the screen: 707 away, seen at 256 per screen 256.
        send(chip, 0x0A, &[0]);
        let row: [i16; 4] = std::array::from_fn(|_| word(chip));
        near(row[0], 707);
        near(row[3], 1000);
        // The next row follows by itself, until $8000 goes in.
        let next: [i16; 4] = std::array::from_fn(|_| word(chip));
        assert!(next[0] <= row[0] && next[3] <= row[3] && next[0] > 690, "{next:?}");
        for v in [-0x8000i16, 0, 0, -0x8000] {
            assert_eq!(chip.status(), 0x80, "only the last word of a row ends it");
            for b in v.to_le_bytes() {
                chip.write(b);
            }
        }
        assert_eq!(chip.status(), 0x84);
        // A point on the ground and its place on the screen agree.
        let chip = &mut Dsp1::default();
        let _: [i16; 4] = ask(chip, 0x02, &[100, 200, 0, 707, 256, 0, 0x2000]);
        let [x, y]: [i16; 2] = ask(chip, 0x0E, &[40, 50]);
        let [h, v, size]: [i16; 3] = ask(chip, 0x06, &[x, y, 0]);
        near(h, 40);
        near(v, 50);
        assert!(size > 92, "nearer than the centre: {size}");
    }

    /// Too flat a view keeps the flattest horizon and moves the picture.
    #[test]
    fn flat_views_are_limited() {
        let chip = &mut Dsp1::default();
        let [offset, horizon, ..]: [i16; 4] = ask(chip, 0x02, &[0, 0, 3000, 0, 256, 0, 15000]);
        assert_eq!([offset, horizon], [12, -46]);
        let [offset, horizon, ..]: [i16; 4] = ask(chip, 0x02, &[0, 0, 3000, 0, 256, 0, 15700]);
        assert_eq!([offset, horizon], [29, -46]);
    }

    #[test]
    fn the_status_says_what_is_next() {
        let chip = &mut Dsp1::default();
        assert_eq!((chip.status(), chip.read()), (0x84, 0x80));
        chip.write(0x80);
        assert_eq!(chip.status(), 0x84, "not a command");
        chip.write(0x0F);
        assert_eq!(chip.status(), 0x80);
        chip.write(0);
        assert_eq!(chip.status(), 0x90);
        chip.write(0);
        assert_eq!((chip.status(), word(chip)), (0x80, 0), "the memory is fine");
        assert_eq!(chip.status(), 0x84);
        // The same command under its other number.
        assert_eq!(ask(chip, 0x30, &[0x6000, 2]), ask::<2>(chip, 0x10, &[0x6000, 2]));
    }

    /// A state taken between any two bytes goes on the same way.
    #[test]
    fn states_continue_exactly() {
        let mut chip = Dsp1::default();
        let mut bytes = vec![0x02];
        bytes.extend([100i16, 200, 0, 707, 256, 0x1000, 0x2000].iter().flat_map(|v| v.to_le_bytes()));
        bytes.extend([0; 8]);
        bytes.extend([0x0A, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 7]);
        for (i, &b) in bytes.iter().enumerate() {
            let mut w = crate::state::Writer::new();
            chip.save(&mut w);
            let state = w.bytes;
            let mut copy = Dsp1::default();
            copy.load(&mut crate::state::Reader::new(&state)).unwrap();
            assert_eq!(format!("{copy:?}"), format!("{chip:?}"), "byte {i}");
            assert!(copy.load(&mut crate::state::Reader::new(&state[1..])).is_err());
            chip.write(b);
        }
    }
}
