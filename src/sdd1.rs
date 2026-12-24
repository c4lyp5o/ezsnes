//! The S-DD1 cartridge chip, as in Star Ocean and Street Fighter Alpha 2: it
//! shows a big ROM in blocks of 1 MiB, and unpacks graphics while DMA copies
//! them to the console.
//!
//! The unpacking follows ares (`ares/sfc/coprocessor/sdd1`, see
//! THIRD_PARTY.md), after Andreas Naive's work on the format: Golomb-coded
//! runs of "as expected" bits, with the odds learnt for each of 32 contexts.
//!
//! A DMA is done in one go here, so a transfer never spans a save state.

use crate::cartridge::Cartridge;
use crate::state::{Reader, Writer};

/// What the ROM block registers $4804-$4807 hold after a reset.
pub const BLOCKS: [u8; 4] = [0, 1, 2, 3];

#[derive(Default)]
pub struct Sdd1 {
    /// $4800 and $4801: the DMA channels to unpack, both must agree. The bit
    /// in $4801 is cleared after the transfer.
    allowed: u8,
    armed: u8,
}

impl Sdd1 {
    /// A read by the console, when it is one of the registers.
    pub fn read(&self, cart: &Cartridge, addr: u32) -> Option<u8> {
        match register(addr)? {
            0 => Some(self.allowed),
            1 => Some(self.armed),
            n @ 4..=7 => Some(cart.rom_blocks()[n - 4]),
            _ => None,
        }
    }

    /// Offer a write by the console; true when a register took it.
    pub fn write(&mut self, cart: &mut Cartridge, addr: u32, value: u8) -> bool {
        match register(addr) {
            Some(0) => self.allowed = value,
            Some(1) => self.armed = value,
            Some(n @ 4..=7) => {
                let mut blocks = cart.rom_blocks();
                blocks[n - 4] = value & 0x8F;
                cart.set_rom_blocks(blocks);
            }
            _ => return false,
        }
        true
    }

    /// DMA channel `ch` starts to read at `addr`: the unpacker, if the chip
    /// is to unpack that.
    pub fn start(&mut self, cart: &Cartridge, ch: usize, addr: u32) -> Option<Unpacker> {
        let bit = 1 << ch;
        if self.allowed & self.armed & bit == 0 || addr < 0xC0_0000 {
            return None;
        }
        self.armed &= !bit;
        Some(Unpacker::new(cart, addr))
    }

    pub fn save(&self, cart: &Cartridge, w: &mut Writer) {
        w.u8(self.allowed);
        w.u8(self.armed);
        w.bytes(&cart.rom_blocks());
    }

    pub fn load(&mut self, r: &mut Reader, cart: &mut Cartridge) -> Result<(), String> {
        self.allowed = r.u8()?;
        self.armed = r.u8()?;
        let blocks = r.bytes(4)?;
        cart.set_rom_blocks(std::array::from_fn(|i| blocks[i] & 0x8F));
        Ok(())
    }
}

/// The register behind `addr`: $4800-$480F in the system banks.
fn register(addr: u32) -> Option<usize> {
    (addr & 0x40_FFF0 == 0x4800).then_some(addr as usize & 15)
}

/// A state of a context: the code its runs are read with, and the states to
/// go to after a whole run of expected bits and after an unexpected one.
const STATES: [(u8, u8, u8); 33] = [
    (0, 25, 25), (0, 2, 1), (0, 3, 1), (0, 4, 2), (0, 5, 3), (1, 6, 4), (1, 7, 5), (1, 8, 6), (1, 9, 7),
    (2, 10, 8), (2, 11, 9), (2, 12, 10), (2, 13, 11), (3, 14, 12), (3, 15, 13), (3, 16, 14), (3, 17, 15),
    (4, 18, 16), (4, 19, 17), (5, 20, 18), (5, 21, 19), (6, 22, 20), (6, 23, 21), (7, 24, 22), (7, 24, 23),
    (0, 26, 1), (1, 27, 2), (2, 28, 4), (3, 29, 8), (4, 30, 12), (5, 31, 16), (6, 32, 18), (7, 24, 22),
];

#[derive(Clone, Copy, Default)]
struct Run {
    /// Expected bits left, and whether an unexpected one ends the run.
    expected: u8,
    ends: bool,
}

#[derive(Clone, Copy, Default)]
struct Context {
    state: u8,
    expected: u8,
}

/// Packed data on its way to the console.
pub struct Unpacker {
    addr: u32,
    /// Bits of the byte at `addr` that are used up.
    bits: u32,
    /// The run being read for each of the 8 codes.
    runs: [Run; 8],
    contexts: [Context; 32],
    /// Bits 7-6 of the first byte say how the bitplanes are laid out, bits
    /// 5-4 which neighbours make the context.
    planes: u8,
    neighbours: u8,
    plane: u8,
    count: u8,
    /// The latest bits of each bitplane.
    history: [u16; 8],
    /// The second byte of a pair of bitplanes.
    second: Option<u8>,
}

impl Unpacker {
    fn new(cart: &Cartridge, addr: u32) -> Self {
        let kind = cart.read_rom(addr);
        let planes = kind & 0xC0;
        Self {
            addr,
            bits: 4,
            runs: Default::default(),
            contexts: Default::default(),
            planes,
            neighbours: kind & 0x30,
            plane: match planes {
                0x00 => 1,
                0x40 => 7,
                _ => 3,
            },
            count: 0,
            history: [0; 8],
            second: None,
        }
    }

    /// The next byte.
    pub fn next(&mut self, cart: &Cartridge) -> u8 {
        if let Some(second) = self.second.take() {
            return second;
        }
        if self.planes == 0xC0 {
            return (0..8).fold(0, |byte, i| byte | self.bit(cart) << i);
        }
        let (mut first, mut second) = (0, 0);
        for _ in 0..8 {
            first = first << 1 | self.bit(cart);
            second = second << 1 | self.bit(cart);
        }
        self.second = Some(second);
        first
    }

    /// The next pixel bit: pick its bitplane and context.
    fn bit(&mut self, cart: &Cartridge) -> u8 {
        let next_pair = self.count & 0x7F == 0;
        self.plane = match self.planes {
            0xC0 => self.count & 7,
            0x40 if next_pair => ((self.plane ^ 1) + 2) & 7,
            0x80 if next_pair => self.plane ^ 3,
            _ => self.plane ^ 1,
        };
        let seen = self.history[self.plane as usize];
        let near = match self.neighbours {
            0x00 => (seen & 0x1C0) >> 5 | seen & 1,
            0x20 => (seen & 0x0C0) >> 5 | seen & 1,
            0x10 => (seen & 0x180) >> 5 | seen & 1,
            _ => (seen & 0x180) >> 5 | seen & 3,
        };
        let bit = self.guess(cart, (self.plane as usize & 1) << 4 | near as usize);
        self.history[self.plane as usize] = seen << 1 | bit as u16;
        self.count = self.count.wrapping_add(1);
        bit
    }

    /// The next bit of a context, which learns from it.
    fn guess(&mut self, cart: &Cartridge, context: usize) -> u8 {
        let Context { state, expected } = self.contexts[context];
        let (code, after_run, after_miss) = STATES[state as usize];
        let mut run = self.runs[code as usize];
        if run.expected == 0 && !run.ends {
            run = self.read_run(cart, code as u32);
        }
        let miss = run.expected == 0;
        if miss {
            run.ends = false;
        } else {
            run.expected -= 1;
        }
        self.runs[code as usize] = run;
        if run.expected == 0 && !run.ends {
            let c = &mut self.contexts[context];
            c.state = if miss { after_miss } else { after_run };
            if miss && state < 2 {
                c.expected ^= 1;
            }
        }
        expected ^ miss as u8
    }

    /// Read a run in Golomb code `code`: a 0 is a whole run of 1 << `code`
    /// expected bits. A 1 and `code` more bits, backwards and inverted, is a
    /// shorter one with an unexpected bit after it.
    fn read_run(&mut self, cart: &Cartridge, code: u32) -> Run {
        let word = (cart.read_rom(self.addr) as u32) << 8 | cart.read_rom(self.next_addr()) as u32;
        let word = (word << self.bits >> 8) as u8;
        self.bits += 1;
        let run = if word & 0x80 == 0 {
            Run { expected: 1 << code, ends: false }
        } else {
            self.bits += code;
            let length = (!(word << 1)).reverse_bits() & ((1u32 << code) - 1) as u8;
            Run { expected: length, ends: true }
        };
        if self.bits >= 8 {
            self.addr = self.next_addr();
            self.bits -= 8;
        }
        run
    }

    /// Packed data runs on through the four blocks.
    fn next_addr(&self) -> u32 {
        (self.addr + 1) & 0xFF_FFFF | 0xC0_0000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every layout of the packed data, against what the ares unpacker makes
    /// of the same bytes (as a hash of 1,000).
    #[test]
    fn unpacks_like_ares() {
        let mut x = 1u32;
        let mut rom: Vec<u8> = (0..0x1_0000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8 & (x >> 16) as u8
            })
            .collect();
        rom[0x7FC0..0x7FD7].copy_from_slice(b"S-DD1 TEST           \x32\x43");
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0] = 0x78;
        let hash = |rom: &[u8]| {
            let mut cart = Cartridge::from_image(rom).unwrap();
            let mut chip = Sdd1::default();
            assert!(chip.write(&mut cart, 0x4800, 0x0C) && chip.write(&mut cart, 0x80_4801, 0x05));
            assert!(chip.start(&cart, 0, 0xC0_0100).is_none(), "not allowed");
            assert!(chip.start(&cart, 3, 0xC0_0100).is_none(), "not armed");
            assert!(chip.start(&cart, 2, 0x00_8100).is_none(), "not in the blocks");
            let mut data = chip.start(&cart, 2, 0xC0_0100).unwrap();
            assert_eq!([0x4800, 0x4801, 0x4805, 0x4802].map(|a| chip.read(&cart, a)), [Some(12), Some(1), Some(1), None]);
            (0..1000).fold(0x811C_9DC5u32, |h, _| (h ^ data.next(&cart) as u32).wrapping_mul(0x0100_0193))
        };
        let hashes: [u32; 16] = std::array::from_fn(|kind| {
            rom[0x100] = (kind as u8) << 4 | 5;
            hash(&rom)
        });
        let ares = [
            0x29A299A5, 0x2A90DC90, 0x0B15A29B, 0x7A7AE906, 0x14325892, 0xE52FC6DF, 0xE06BDBCD, 0x45A529AF,
            0x16A323C0, 0x5B991A25, 0x301E02DC, 0x9A54939F, 0x1BE18B9C, 0xDD7EDA0B, 0x4152030C, 0xC0F5DAF1,
        ];
        assert_eq!(hashes, ares);
    }
}
