//! Rewind: the machine as it was before each of the last frames, stepped back
//! through on request.
//!
//! Only the newest snapshot is kept whole. Each older one is the bytes in
//! which it differs from the next, usually a few KiB, so many seconds fit in
//! little memory. Snapshots leave the picture out: stepping back runs the
//! frame before again, which draws it.

use std::collections::VecDeque;

use crate::machine::Machine;

/// Frames kept: 15 seconds of play.
pub const FRAMES: usize = 15 * 60;
/// Memory limit for the history, for games that change a lot every frame.
const MAX_BYTES: usize = 64 << 20;
/// States are compared in blocks of this many bytes.
const BLOCK: usize = 32;

/// The state before a frame ran, and the buttons held in that frame.
struct Newest {
    state: Vec<u8>,
    pad: u16,
}

#[derive(Default)]
pub struct Rewind {
    newest: Option<Newest>,
    /// Oldest first: the way back from the next state, and the frame's buttons.
    older: VecDeque<(Vec<u8>, u16)>,
    bytes: usize,
    /// An old buffer, kept for its allocation.
    spare: Vec<u8>,
}

impl Rewind {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call before each frame, with the buttons it will run with.
    pub fn record(&mut self, m: &Machine, pad: u16) {
        let state = m.snapshot_into(std::mem::take(&mut self.spare));
        if let Some(old) = self.newest.take() {
            let back = diff(&state, &old.state);
            self.bytes += back.len();
            self.older.push_back((back, old.pad));
            self.spare = old.state;
        }
        self.newest = Some(Newest { state, pad });
        while self.older.len() >= FRAMES || self.bytes > MAX_BYTES {
            let Some((gone, _)) = self.older.pop_front() else { break };
            self.bytes -= gone.len();
        }
    }

    /// Put the machine back to before the last recorded frame, with the
    /// picture of that moment. False when there is nothing further back.
    pub fn step_back(&mut self, m: &mut Machine) -> bool {
        let Some(Newest { mut state, .. }) = self.newest.take() else { return false };
        let Some((back, pad)) = self.older.pop_back() else {
            // The oldest moment kept; nothing before it to draw it from.
            return m.load(&state).is_ok();
        };
        self.bytes -= back.len();
        patch(&mut state, &back);
        if m.load(&state).is_err() {
            self.clear();
            return false;
        }
        m.set_joypad(pad, 0);
        m.run_frame();
        m.apu.drain_samples();
        self.newest = Some(Newest { state, pad });
        true
    }

    /// Forget everything (a new game, a loaded state).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Frames that can still be stepped back.
    pub fn frames(&self) -> usize {
        self.older.len() + usize::from(self.newest.is_some())
    }

    /// Memory the history uses, without the newest state.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// What turns `from` into `to` (same length): runs of offset, length, bytes.
fn diff(from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len(), "snapshots of one game have one size");
    let mut out = Vec::new();
    let changed = |i: usize| {
        let end = (i + BLOCK).min(to.len());
        i < to.len() && from[i..end] != to[i..end]
    };
    let mut i = 0;
    while i < to.len() {
        if !changed(i) {
            i += BLOCK;
            continue;
        }
        let start = i;
        while changed(i) {
            i += BLOCK;
        }
        let run = &to[start..i.min(to.len())];
        out.extend_from_slice(&(start as u32).to_le_bytes());
        out.extend_from_slice(&(run.len() as u32).to_le_bytes());
        out.extend_from_slice(run);
    }
    out
}

/// Apply a [`diff`].
fn patch(state: &mut [u8], mut diff: &[u8]) {
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    while !diff.is_empty() {
        let (at, len) = (word(diff), word(&diff[4..]));
        state[at..at + len].copy_from_slice(&diff[8..8 + len]);
        diff = &diff[8 + len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cartridge::Cartridge;
    use crate::machine::Button;

    /// Counts frames in $20 and adds up the pad in $22; the backdrop colour
    /// follows the count, so every frame looks different.
    fn machine() -> Machine {
        let mut rom = vec![0u8; 0x8000];
        let code = [
            0x18, 0xFB, 0xE2, 0x20, // native mode, 8-bit A
            0xA9, 0x0F, 0x8D, 0x00, 0x21, // full brightness
            0xA9, 0x81, 0x8D, 0x00, 0x42, // NMI and joypad read on
            0xCB, 0x80, 0xFD, // sleep for ever
        ];
        rom[..code.len()].copy_from_slice(&code);
        let nmi = [
            0xE6, 0x20, 0xAD, 0x19, 0x42, 0x18, 0x65, 0x22, 0x85, 0x22, // INC $20; $22 += pad
            0x9C, 0x21, 0x21, 0xA5, 0x20, 0x8D, 0x22, 0x21, 0x9C, 0x22, 0x21, // CGRAM 0 = $20
            0x40,
        ];
        rom[0x1000..0x1000 + nmi.len()].copy_from_slice(&nmi);
        rom[0x7FEA..0x7FEC].copy_from_slice(&0x9000u16.to_le_bytes());
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        let mut m = Machine::new(Cartridge::from_image(&rom).unwrap());
        m.reset();
        m
    }

    fn pad(frame: usize) -> u16 {
        if frame.is_multiple_of(3) { Button::RIGHT } else { 0 }
    }

    #[test]
    fn steps_back_through_exactly_the_same_moments() {
        let (mut m, mut rw) = (machine(), Rewind::new());
        let mut seen = vec![m.save()];
        for frame in 0..40 {
            rw.record(&m, pad(frame));
            m.set_joypad(pad(frame), 0);
            m.run_frame();
            seen.push(m.save());
        }
        assert!(m.wram[0x20] > 30 && m.wram[0x22] > 5, "the program runs");
        assert_ne!(m.frame()[0], 0, "and draws");
        assert_eq!(rw.frames(), 40);
        seen.pop();
        // Everything matches, the picture included.
        while seen.len() > 1 {
            assert!(rw.step_back(&mut m));
            assert!(m.save() == seen.pop().unwrap(), "{} moments left", seen.len());
        }
        assert!(rw.step_back(&mut m));
        assert_eq!(m.frame_count, 0);
        assert!(!rw.step_back(&mut m), "nothing further back");
    }

    #[test]
    fn keeps_fifteen_seconds_in_little_memory() {
        let (mut m, mut rw) = (machine(), Rewind::new());
        for _ in 0..FRAMES + 50 {
            rw.record(&m, 0);
            m.run_frame();
            m.apu.drain_samples();
        }
        assert_eq!(rw.frames(), FRAMES);
        assert!(rw.bytes() < 4 << 20, "{} bytes", rw.bytes());
        rw.clear();
        assert_eq!((rw.frames(), rw.bytes()), (0, 0));
    }

    #[test]
    fn a_diff_restores_the_other_state() {
        let a: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let mut b = a.clone();
        for i in [0, 31, 32, 500, 501, 999] {
            b[i] ^= 0x55;
        }
        let mut c = b.clone();
        patch(&mut c, &diff(&b, &a));
        assert_eq!(c, a);
        assert!(diff(&a, &a).is_empty());
    }
}
