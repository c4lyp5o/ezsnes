//! The SA-1 cartridge chip: a second 65816 at 10.74 MHz, three times the
//! console's own, with 2 KiB of its own RAM (I-RAM), a switchable view of the
//! ROM, shared save RAM (BW-RAM), DMA with bitmap-to-tile conversion, a
//! multiplier and divider, a bit-stream reader and a timer.
//!
//! The chip runs after each instruction of the console's CPU for the time
//! that instruction took, so the two are never more than one instruction (or
//! one DMA) apart. Waits for a shared bus are not modelled: the chip runs a
//! little faster than the real one when both sides use the same memory.
//!
//! Register behaviour follows ares (`ares/sfc/coprocessor/sa1`).

use crate::cartridge::Cartridge;
use crate::cpu::{Bus, Cpu};
use crate::state::{Reader, Writer};

/// Chip cycles in one cycle of the console's CPU.
const SPEED: i32 = 3;

// Interrupt flags, as bits of `Chip::flags`.
const TO_SNES: u8 = 0x80;
const TO_SNES_DMA: u8 = 0x20;
// ... and of `Chip::own_flags` ($2301, enabled by the same bits of $220A).
const OWN_IRQ: u8 = 0x80;
const OWN_TIMER: u8 = 0x40;
const OWN_DMA: u8 = 0x20;
const OWN_NMI: u8 = 0x10;

pub struct Sa1 {
    cpu: Cpu,
    chip: Chip,
    /// Chip cycles still to run; negative after an instruction ran over.
    owed: i32,
    /// The CPU goes round a loop that cannot end before something outside
    /// changes: another write by the console, or the timer. It then goes on
    /// from the top of the loop, so it can notice up to one round early or late.
    idle: bool,
    /// The last backward branch: the CPU after it, and `Chip::effects` then.
    mark: Option<(Cpu, u32)>,
}

/// Everything but the CPU.
struct Chip {
    /// $2200-$225F as last written. DMA and the bit reader move their
    /// addresses along in here.
    regs: [u8; 0x60],
    iram: [u8; 0x800],
    /// Interrupts for the console ($2300).
    flags: u8,
    /// Interrupts for the chip's own CPU ($2301).
    own_flags: u8,
    /// An NMI the CPU has yet to be told of.
    nmi: bool,
    /// Type 1 conversion is on: the console's reads of BW-RAM give tiles.
    converting: bool,
    /// Type 2 conversion: the next line of the tile pair.
    line: u8,
    /// Arithmetic result (40 bits) and its overflow flag.
    result: u64,
    overflow: bool,
    /// Bits of the byte at VDA already used by the bit reader.
    bit: u8,
    /// Timer position in master clocks from the top of its frame.
    clock: u32,
    /// The timer's dot and line as last latched.
    latched: [u16; 2],
    /// Last byte on the chip's bus.
    open_bus: u8,
    /// Cycles used by the running instruction.
    cycles: i32,
    /// Counts what can change the outcome of a loop: see `Sa1::idle`.
    effects: u32,
}

/// The chip's CPU sees the cartridge through this.
struct ChipBus<'a> {
    chip: &'a mut Chip,
    cart: &'a mut Cartridge,
}

/// $00-$3F and $80-$BF, where registers and the small windows are.
fn system(addr: u32) -> bool {
    addr & 0x40_0000 == 0
}

fn is_rom(addr: u32) -> bool {
    addr & 0x40_8000 == 0x00_8000 || addr & 0xC0_0000 == 0xC0_0000
}

fn sram_read(cart: &Cartridge, at: usize) -> u8 {
    if cart.sram.is_empty() { 0 } else { cart.sram[at % cart.sram.len()] }
}

fn sram_write(cart: &mut Cartridge, at: usize, value: u8) {
    if !cart.sram.is_empty() {
        let at = at % cart.sram.len();
        cart.sram[at] = value;
    }
}

impl Default for Sa1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sa1 {
    pub fn new() -> Self {
        Self { cpu: Cpu::new(), chip: Chip::new(), owed: 0, idle: false, mark: None }
    }

    /// The console's reset. I-RAM keeps its contents.
    pub fn reset(&mut self, cart: &mut Cartridge) {
        let iram = self.chip.iram;
        *self = Self::new();
        self.chip.iram = iram;
        self.map_rom(cart);
    }

    /// The byte of I-RAM at `off`, for a cheat.
    pub fn iram_byte(&mut self, off: usize) -> &mut u8 {
        &mut self.chip.iram[off & 0x7FF]
    }

    fn map_rom(&self, cart: &mut Cartridge) {
        cart.set_rom_blocks([0x20, 0x21, 0x22, 0x23].map(|r| self.chip.regs[r]));
    }

    /// The chip holds the console's IRQ line.
    pub fn snes_irq(&self) -> bool {
        self.chip.flags & self.chip.regs[0x01] & (TO_SNES | TO_SNES_DMA) != 0
    }

    /// The console's NMI or IRQ vector comes from the chip, not the ROM.
    pub fn replaces_vectors(&self) -> bool {
        self.chip.regs[0x09] & 0x50 != 0
    }

    /// Forget the loop seen so far. Called between frames, so that a state
    /// saved there goes on exactly like the original.
    pub fn new_frame(&mut self) {
        self.mark = None;
    }

    /// Run for `cycles` cycles of the console's CPU and return them. With
    /// `until_irq`, stop when the chip raises an IRQ for the console and
    /// return the time that took.
    pub fn run(&mut self, cart: &mut Cartridge, cycles: u32, until_irq: bool) -> u32 {
        self.owed += cycles as i32 * SPEED;
        let watch = until_irq && !self.snes_irq();
        while self.owed > 0 {
            self.cpu.set_irq(self.chip.own_flags & self.chip.regs[0x0A] & 0xE0 != 0);
            if std::mem::take(&mut self.chip.nmi) {
                self.cpu.trigger_nmi();
            }
            // Held in reset, told to wait, or asleep.
            if self.idle || self.chip.regs[0x00] & 0x60 != 0 || self.cpu.halted() {
                let event = self.chip.next_timer().map_or(i32::MAX, |clocks| clocks.div_ceil(2) as i32);
                let n = self.owed.min(event);
                self.owed -= n;
                self.idle &= !self.chip.tick(n);
                continue;
            }
            let (pc, bank) = (self.cpu.pc, self.cpu.pbr);
            self.chip.cycles = 0;
            self.cpu.step(&mut ChipBus { chip: &mut self.chip, cart });
            let n = self.chip.cycles;
            self.owed -= n;
            self.chip.tick(n);
            // Back at the same place in the same state, with nothing done in
            // between: the next round will be the same.
            if pc.wrapping_sub(self.cpu.pc) < 32 && bank == self.cpu.pbr {
                match &self.mark {
                    Some((cpu, effects)) if *effects == self.chip.effects && *cpu == self.cpu => {
                        self.idle = true;
                    }
                    _ => self.mark = Some((self.cpu.clone(), self.chip.effects)),
                }
            }
            if watch && self.snes_irq() && self.owed > 0 {
                let left = self.owed / SPEED;
                self.owed -= left * SPEED;
                return cycles - left as u32;
            }
        }
        cycles
    }

    /// A read by the console; `None` where the chip has nothing mapped.
    pub fn snes_read(&mut self, cart: &Cartridge, addr: u32, open_bus: u8) -> Option<u8> {
        let off = addr as usize & 0xFFFF;
        let chip = &mut self.chip;
        let at = match off {
            _ if addr & 0xF0_0000 == 0x40_0000 => addr as usize,
            _ if !system(addr) => return None,
            0x2300 => {
                let switches = chip.regs[0x09] & 0x5F;
                return Some(chip.flags | switches);
            }
            0x2200..=0x23FF => return Some(open_bus),
            0x3000..=0x37FF => return Some(chip.iram[off & 0x7FF]),
            0x6000..=0x7FFF => (chip.regs[0x24] as usize & 0x1F) << 13 | off & 0x1FFF,
            0xFFEA | 0xFFEB if addr >> 16 == 0 && chip.regs[0x09] & 0x10 != 0 => {
                return Some(chip.regs[0x0C + (off & 1)]);
            }
            0xFFEE | 0xFFEF if addr >> 16 == 0 && chip.regs[0x09] & 0x40 != 0 => {
                return Some(chip.regs[0x0E + (off & 1)]);
            }
            _ => return None,
        };
        if chip.converting {
            self.idle = false;
            return Some(chip.converted(cart, at));
        }
        Some(sram_read(cart, at))
    }

    /// A write by the console; false where the chip has nothing mapped.
    pub fn snes_write(&mut self, cart: &mut Cartridge, addr: u32, value: u8) -> bool {
        let off = addr as usize & 0xFFFF;
        match off {
            _ if addr & 0xF0_0000 == 0x40_0000 => self.chip.bwram_write(cart, addr as usize, value),
            _ if !system(addr) => return false,
            0x2200..=0x23FF => self.snes_register(cart, off & 0x1FF, value),
            0x3000..=0x37FF => {
                if self.chip.regs[0x29] >> (off >> 8 & 7) & 1 != 0 {
                    self.chip.iram[off & 0x7FF] = value;
                }
            }
            0x6000..=0x7FFF => {
                let page = (self.chip.regs[0x24] as usize & 0x1F) << 13;
                self.chip.bwram_write(cart, page | off & 0x1FFF, value);
            }
            _ => return false,
        }
        self.chip.effects = self.chip.effects.wrapping_add(1);
        self.idle = false;
        true
    }

    /// $2200-$2208, $2220-$2224, $2226, $2228, $2229 and the DMA addresses
    /// belong to the console.
    fn snes_register(&mut self, cart: &mut Cartridge, reg: usize, value: u8) {
        let chip = &mut self.chip;
        match reg {
            0x00 => {
                if chip.regs[0x00] & 0x20 != 0 && value & 0x20 == 0 {
                    // Out of reset: start at the vector in $2203.
                    self.cpu = Cpu::new();
                    self.cpu.reset_pending = false;
                    self.cpu.pc = chip.word(0x03);
                    chip.regs[0x2A] = 0;
                }
                chip.regs[0x00] = value;
                if value & 0x80 != 0 {
                    chip.own_flags |= OWN_IRQ;
                }
                if value & 0x10 != 0 {
                    chip.own_flags |= OWN_NMI;
                    chip.nmi |= chip.regs[0x0A] & OWN_NMI != 0;
                }
            }
            0x02 => chip.flags &= !(value & (TO_SNES | TO_SNES_DMA)),
            0x20..=0x23 => {
                chip.regs[reg] = value;
                self.map_rom(cart);
            }
            0x01 | 0x03..=0x08 | 0x24 | 0x26 | 0x28 | 0x29 => chip.regs[reg] = value,
            0x31..=0x37 => chip.dma_register(cart, reg, value),
            _ => {}
        }
    }

    pub fn save(&self, w: &mut Writer) {
        let c = &self.chip;
        self.cpu.save(w);
        w.bytes(&c.regs);
        w.bytes(&c.iram);
        w.u8(c.flags);
        w.u8(c.own_flags);
        w.bool(c.nmi);
        w.bool(c.converting);
        w.u8(c.line);
        w.u64(c.result);
        w.bool(c.overflow);
        w.u8(c.bit);
        w.u32(c.clock);
        w.u16s(&c.latched);
        w.u8(c.open_bus);
        w.u32(self.owed as u32);
        w.bool(self.idle);
    }

    pub fn load(&mut self, r: &mut Reader, cart: &mut Cartridge) -> Result<(), String> {
        self.cpu.load(r)?;
        let c = &mut self.chip;
        c.regs.copy_from_slice(r.bytes(0x60)?);
        c.iram.copy_from_slice(r.bytes(0x800)?);
        c.flags = r.u8()?;
        c.own_flags = r.u8()?;
        c.nmi = r.bool()?;
        c.converting = r.bool()?;
        c.line = r.u8()? & 15;
        c.result = r.u64()?;
        c.overflow = r.bool()?;
        c.bit = r.u8()? & 7;
        let clock = r.u32()?;
        let (line, lines) = c.timer_size();
        c.clock = clock % (line * lines);
        c.latched = [r.u16()?, r.u16()?];
        c.open_bus = r.u8()?;
        // Never more than a cycle or an instruction off; a damaged file must
        // not make the chip run for hours.
        self.owed = (r.u32()? as i32).clamp(-0x40000, SPEED);
        self.idle = r.bool()?;
        self.mark = None;
        self.map_rom(cart);
        Ok(())
    }
}

impl Chip {
    fn new() -> Self {
        let mut regs = [0; 0x60];
        regs[0x00] = 0x20; // held in reset
        regs[0x20..0x24].copy_from_slice(&[0, 1, 2, 3]);
        regs[0x28] = 0x0F;
        Self {
            regs,
            iram: [0; 0x800],
            flags: 0,
            own_flags: 0,
            nmi: false,
            converting: false,
            line: 0,
            result: 0,
            overflow: false,
            bit: 0,
            clock: 0,
            latched: [0; 2],
            open_bus: 0,
            cycles: 0,
            effects: 0,
        }
    }

    fn word(&self, reg: usize) -> u16 {
        u16::from_le_bytes([self.regs[reg], self.regs[reg + 1]])
    }

    fn long(&self, reg: usize) -> u32 {
        self.word(reg) as u32 | (self.regs[reg + 2] as u32) << 16
    }

    fn set_long(&mut self, reg: usize, value: u32) {
        self.regs[reg..reg + 3].copy_from_slice(&value.to_le_bytes()[..3]);
    }

    // --- timer ------------------------------------------------------------

    /// Clocks in a line and lines in a frame: the TV's, or a plain 20-bit
    /// counter with $2210 bit 7.
    fn timer_size(&self) -> (u32, u32) {
        if self.regs[0x10] & 0x80 == 0 { (1364, 262) } else { (2048, 512) }
    }

    /// Clocks until the timer next raises its interrupt.
    fn next_timer(&self) -> Option<u32> {
        let mode = self.regs[0x10] & 3;
        if mode == 0 {
            return None;
        }
        let (line, lines) = self.timer_size();
        let h = if mode & 1 != 0 { (self.word(0x12) as u32 & 0x1FF) * 4 } else { 0 };
        let v = self.word(0x14) as u32 & 0x1FF;
        let (at, every) = if mode & 2 != 0 { (v * line + h, line * lines) } else { (h, line) };
        if h >= line || at >= every {
            return None;
        }
        let ahead = (at + every - self.clock % every) % every;
        Some(if ahead == 0 { every } else { ahead })
    }

    /// Let `cycles` pass; true when the timer went off.
    #[inline]
    fn tick(&mut self, cycles: i32) -> bool {
        let clocks = cycles as u32 * 2;
        let fired = self.next_timer().is_some_and(|at| at <= clocks);
        if fired {
            self.own_flags |= OWN_TIMER;
            self.effects = self.effects.wrapping_add(1);
        }
        let (line, lines) = self.timer_size();
        self.clock += clocks;
        if self.clock >= line * lines {
            self.clock %= line * lines;
        }
        fired
    }

    // --- memory -----------------------------------------------------------

    /// Write BW-RAM by its plain address. The first 256 << n bytes are
    /// protected while neither side has writing enabled.
    fn bwram_write(&self, cart: &mut Cartridge, at: usize, value: u8) {
        let enabled = (self.regs[0x26] | self.regs[0x27]) & 0x80 != 0;
        if enabled || at & 0x3_FFFF >= 0x100 << (self.regs[0x28] & 15) {
            sram_write(cart, at, value);
        }
    }

    /// Where pixel `at` of the bitmap view of BW-RAM is: the byte, the shift
    /// and the mask (two pixels to a byte, or four with $223F bit 7).
    fn pixel(&self, at: usize) -> (usize, usize, u8) {
        let at = at & 0xF_FFFF;
        if self.regs[0x3F] & 0x80 == 0 { (at >> 1, (at & 1) * 4, 15) } else { (at >> 2, (at & 3) * 2, 3) }
    }

    fn pixel_read(&self, cart: &Cartridge, at: usize) -> u8 {
        let (byte, shift, mask) = self.pixel(at);
        sram_read(cart, byte) >> shift & mask
    }

    fn pixel_write(&self, cart: &mut Cartridge, at: usize, value: u8) {
        let (byte, shift, mask) = self.pixel(at);
        let old = sram_read(cart, byte);
        sram_write(cart, byte, old & !(mask << shift) | (value & mask) << shift);
    }

    /// The chip's own 8 KiB window at $6000: a page of BW-RAM, or of its
    /// bitmap view (second value).
    fn window(&self, off: usize) -> (usize, bool) {
        let bitmap = self.regs[0x25] & 0x80 != 0;
        let page = self.regs[0x25] as usize & if bitmap { 0x7F } else { 0x1F };
        (page << 13 | off & 0x1FFF, bitmap)
    }

    // --- the bit reader ---------------------------------------------------

    fn stream_byte(&self, cart: &Cartridge, addr: u32) -> u8 {
        let off = addr as usize & 0xFFFF;
        match off {
            _ if is_rom(addr) => cart.read_rom(addr),
            _ if addr & 0xF0_0000 == 0x40_0000 => sram_read(cart, addr as usize),
            _ if !system(addr) => 0xFF,
            0x6000..=0x7FFF => sram_read(cart, addr as usize),
            0x0000..=0x07FF | 0x3000..=0x37FF => self.iram[off & 0x7FF],
            _ => 0xFF,
        }
    }

    /// The next 16 bits of the stream.
    fn stream(&self, cart: &Cartridge) -> u16 {
        let at = self.long(0x59);
        let bits = (0..3).fold(0u32, |bits, i| {
            bits | (self.stream_byte(cart, at.wrapping_add(i) & 0xFF_FFFF) as u32) << (8 * i)
        });
        (bits >> self.bit) as u16
    }

    fn stream_skip(&mut self) {
        let n = match self.regs[0x58] & 15 {
            0 => 16,
            n => n,
        };
        let bit = self.bit + n;
        self.set_long(0x59, self.long(0x59).wrapping_add(bit as u32 / 8));
        self.bit = bit & 7;
    }

    // --- DMA --------------------------------------------------------------

    /// $2231-$2237, which both sides may write. The last byte of the target
    /// address starts the transfer.
    fn dma_register(&mut self, cart: &mut Cartridge, reg: usize, value: u8) {
        self.regs[reg] = value;
        let control = self.regs[0x30];
        let (on, convert) = (control & 0x80 != 0, control & 0x20 != 0);
        let to_bwram = control & 0x04 != 0;
        match reg {
            0x31 if value & 0x80 != 0 => self.converting = false,
            0x36 if on && convert && control & 0x10 != 0 => {
                // Type 1: the console's own DMA does the reading.
                self.converting = true;
                self.flags |= TO_SNES_DMA;
            }
            0x36 if on && !convert && !to_bwram => self.dma(cart, control),
            0x37 if on && !convert && to_bwram => self.dma(cart, control),
            _ => {}
        }
    }

    /// Copy between ROM, BW-RAM and I-RAM.
    fn dma(&mut self, cart: &mut Cartridge, control: u8) {
        let (from, to_bwram) = (control & 3, control & 0x04 != 0);
        let (source, target) = (self.long(0x32), self.long(0x35));
        let count = self.word(0x38) as u32;
        for i in 0..count {
            let (s, t) = (source.wrapping_add(i) & 0xFF_FFFF, target.wrapping_add(i) as usize);
            let v = match (from, to_bwram) {
                (0, _) => cart.read_rom(s),
                (1, false) => sram_read(cart, s as usize),
                (2, true) => self.iram[s as usize & 0x7FF],
                _ => continue, // to itself: nothing happens
            };
            if to_bwram {
                sram_write(cart, t, v);
            } else {
                self.iram[t & 0x7FF] = v;
            }
        }
        self.cycles += (count * if from == 0 && !to_bwram { 1 } else { 2 }) as i32;
        self.set_long(0x32, source.wrapping_add(count));
        self.set_long(0x35, target.wrapping_add(count));
        self.regs[0x38..0x3A].fill(0);
        self.own_flags |= OWN_DMA;
    }

    /// Bits per pixel of a conversion as a power of two: 8, 4 or 2.
    fn depth(&self) -> u32 {
        3 - (self.regs[0x31] & 3).min(2) as u32
    }

    /// Where byte `i` of a tile line goes: planes come in pairs, 16 apart.
    fn plane(i: usize) -> usize {
        (i & 6) << 3 | i & 1
    }

    /// Type 1 conversion: BW-RAM holds a bitmap, the console reads tiles.
    /// Each new tile is converted into I-RAM when its first byte is read.
    fn converted(&mut self, cart: &Cartridge, at: usize) -> u8 {
        let depth = self.depth();
        let (bytes, tile_size) = (1usize << depth, 8usize << depth);
        let target = self.long(0x35) as usize;
        if at & (tile_size - 1) == 0 {
            let across = (self.regs[0x31] >> 2 & 7).min(5);
            let source = self.long(0x32) as usize;
            let tile = (at.wrapping_sub(source) & cart.sram.len().wrapping_sub(1)) / tile_size;
            let stride = bytes << across;
            let from = source + (tile >> across) * 8 * stride + (tile & ((1 << across) - 1)) * bytes;
            for y in 0..8 {
                let mut out = [0u8; 8];
                for x in 0..8 {
                    let bit = x * bytes;
                    let pixel = sram_read(cart, from + y * stride + bit / 8) >> (bit % 8);
                    for (plane, o) in out[..bytes].iter_mut().enumerate() {
                        *o |= (pixel >> plane & 1) << (7 - x);
                    }
                }
                for (i, o) in out[..bytes].iter().enumerate() {
                    self.iram[(target + y * 2 + Self::plane(i)) & 0x7FF] = *o;
                }
            }
            self.effects = self.effects.wrapping_add(1);
        }
        self.iram[(target + (at & (tile_size - 1))) & 0x7FF]
    }

    /// Type 2 conversion: eight pixels from $2240 or $2248 become one line of
    /// a tile in I-RAM.
    fn convert_line(&mut self) {
        let bytes = 1usize << self.depth();
        let line = self.line as usize;
        let pixels = 0x40 + (line & 1) * 8;
        let target = (self.long(0x35) as usize & 0x7FF & !(16 * bytes - 1)) + (line & 8) * bytes + (line & 7) * 2;
        for i in 0..bytes {
            let byte = (0..8).fold(0, |b, x| b | (self.regs[pixels + x] >> i & 1) << (7 - x));
            self.iram[(target + Self::plane(i)) & 0x7FF] = byte;
        }
        self.line = (self.line + 1) & 15;
    }

    // --- arithmetic -------------------------------------------------------

    /// Writing the high byte of the second operand calculates.
    fn calculate(&mut self) {
        let (a, b) = (self.word(0x51) as i16 as i64, self.word(0x53));
        let product = a * b as i16 as i64;
        match self.regs[0x50] & 3 {
            0 => self.result = product as u32 as u64,
            1 => {
                // The dividend is signed and the divisor is not; the
                // remainder is never negative.
                let b = b as i64;
                self.result = if b == 0 {
                    0
                } else {
                    (a.rem_euclid(b) as u64) << 16 | a.div_euclid(b) as u16 as u64
                };
                self.regs[0x51..0x53].fill(0);
            }
            _ => {
                let sum = self.result.wrapping_add(product as u64);
                self.overflow = sum >> 40 != 0;
                self.result = sum & 0xFF_FFFF_FFFF;
            }
        }
        self.regs[0x53..0x55].fill(0);
    }

    // --- registers, from the chip's side ------------------------------------

    fn register_read(&mut self, cart: &Cartridge, reg: usize) -> u8 {
        match reg {
            0x101 => self.own_flags | self.regs[0x00] & 0x0F,
            0x102..=0x105 => {
                if reg == 0x102 {
                    let line = self.timer_size().0;
                    self.latched = [(self.clock % line / 4) as u16, (self.clock / line) as u16];
                }
                self.effects = self.effects.wrapping_add(1);
                self.latched[(reg - 0x102) / 2].to_le_bytes()[reg & 1]
            }
            0x106..=0x10A => (self.result >> (8 * (reg - 0x106))) as u8,
            0x10B => (self.overflow as u8) << 7,
            0x10C => self.stream(cart) as u8,
            0x10D => {
                let v = (self.stream(cart) >> 8) as u8;
                if self.regs[0x58] & 0x80 != 0 {
                    self.stream_skip();
                    self.effects = self.effects.wrapping_add(1);
                }
                v
            }
            _ => 0xFF,
        }
    }

    fn register_write(&mut self, cart: &mut Cartridge, reg: usize, value: u8) {
        match reg {
            0x09 => {
                self.regs[reg] = value;
                self.flags |= value & TO_SNES;
            }
            0x0A => {
                // Enabling the NMI while its flag is up fires one.
                self.nmi |= value & !self.regs[reg] & self.own_flags & OWN_NMI != 0;
                self.regs[reg] = value;
            }
            0x0B => self.own_flags &= !(value & 0xF0),
            0x10 => {
                let (line, _) = self.timer_size();
                let (h, v) = (self.clock % line, self.clock / line);
                self.regs[reg] = value;
                let (line, lines) = self.timer_size();
                self.clock = v % lines * line + h % line;
            }
            0x11 => self.clock = 0,
            0x30 => {
                self.regs[reg] = value;
                if value & 0x80 == 0 {
                    self.line = 0;
                }
            }
            0x31..=0x37 => self.dma_register(cart, reg, value),
            0x47 | 0x4F => {
                self.regs[reg] = value;
                if self.regs[0x30] & 0xB0 == 0xA0 {
                    self.convert_line();
                }
            }
            0x50 => {
                self.regs[reg] = value;
                if value & 2 != 0 {
                    self.result = 0;
                }
            }
            0x54 => {
                self.regs[reg] = value;
                self.calculate();
            }
            0x58 => {
                self.regs[reg] = value;
                if value & 0x80 == 0 {
                    self.stream_skip();
                }
            }
            0x5B => {
                self.regs[reg] = value;
                self.bit = 0;
            }
            0x0C..=0x0F | 0x12..=0x15 | 0x25 | 0x27 | 0x2A | 0x38 | 0x39 | 0x3F..=0x5A => {
                self.regs[reg] = value;
            }
            _ => {}
        }
    }
}

impl Bus for ChipBus<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        let off = addr as usize & 0xFFFF;
        let chip = &mut *self.chip;
        chip.cycles += 1;
        let v = match off {
            _ if is_rom(addr) => match (addr >> 16, off) {
                // The interrupt vectors are registers.
                (0, 0xFFEA | 0xFFEB | 0xFFFA | 0xFFFB) => chip.regs[0x05 + (off & 1)],
                (0, 0xFFEE | 0xFFEF | 0xFFFE | 0xFFFF) => chip.regs[0x07 + (off & 1)],
                _ => self.cart.read_rom(addr),
            },
            _ if !system(addr) => match addr >> 20 {
                4 | 5 => {
                    chip.cycles += 1;
                    sram_read(self.cart, addr as usize)
                }
                6 => {
                    chip.cycles += 1;
                    chip.pixel_read(self.cart, addr as usize)
                }
                _ => chip.open_bus,
            },
            0x0000..=0x07FF | 0x3000..=0x37FF => chip.iram[off & 0x7FF],
            0x2200..=0x23FF => chip.register_read(self.cart, off & 0x1FF),
            0x6000..=0x7FFF => {
                chip.cycles += 1;
                match chip.window(off) {
                    (at, false) => sram_read(self.cart, at),
                    (at, true) => chip.pixel_read(self.cart, at),
                }
            }
            _ => chip.open_bus,
        };
        chip.open_bus = v;
        v
    }

    fn write(&mut self, addr: u32, value: u8) {
        let off = addr as usize & 0xFFFF;
        let chip = &mut *self.chip;
        chip.cycles += 1;
        chip.effects = chip.effects.wrapping_add(1);
        chip.open_bus = value;
        match off {
            _ if is_rom(addr) => {}
            _ if !system(addr) => match addr >> 20 {
                4 | 5 => {
                    chip.cycles += 1;
                    chip.bwram_write(self.cart, addr as usize, value);
                }
                6 => {
                    chip.cycles += 1;
                    chip.pixel_write(self.cart, addr as usize, value);
                }
                _ => {}
            },
            0x0000..=0x07FF | 0x3000..=0x37FF => {
                if chip.regs[0x2A] >> (off >> 8 & 7) & 1 != 0 {
                    chip.iram[off & 0x7FF] = value;
                }
            }
            0x2200..=0x23FF => chip.register_write(self.cart, off & 0x1FF, value),
            0x6000..=0x7FFF => {
                chip.cycles += 1;
                match chip.window(off) {
                    (at, false) => chip.bwram_write(self.cart, at, value),
                    (at, true) => chip.pixel_write(self.cart, at, value),
                }
            }
            _ => {}
        }
    }

    fn idle(&mut self) {
        self.chip.cycles += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 8 MiB whose every byte tells its 64 KiB bank and place, 32 KiB BW-RAM.
    fn cart() -> Cartridge {
        let mut rom: Vec<u8> = (0..0x80_0000usize).map(|i| (i >> 16) as u8 ^ (i >> 8) as u8 ^ i as u8).collect();
        rom[0x7FD5] = 0x23;
        rom[0x7FD6] = 0x35;
        rom[0x7FD8] = 5;
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0] = 0x78;
        // Tie the checksum, so the header is found here and nowhere else.
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0, 0, 0xFF, 0xFF]);
        rom[0x7FC0..0x7FD5].fill(b' ');
        Cartridge::from_image(&rom).unwrap()
    }

    /// The chip's side of the bus.
    fn write(s: &mut Sa1, c: &mut Cartridge, addr: u32, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            ChipBus { chip: &mut s.chip, cart: c }.write(addr + i as u32, b);
        }
    }
    fn read(s: &mut Sa1, c: &mut Cartridge, addr: u32) -> u8 {
        ChipBus { chip: &mut s.chip, cart: c }.read(addr)
    }
    fn setup() -> (Sa1, Cartridge) {
        let (mut s, mut c) = (Sa1::new(), cart());
        assert_eq!((c.mapping_name(), c.sram.len(), c.battery), ("SA-1", 0x8000, true));
        // All RAM writable from both sides.
        s.snes_write(&mut c, 0x2226, 0x80);
        s.snes_write(&mut c, 0x2229, 0xFF);
        write(&mut s, &mut c, 0x222A, &[0xFF]);
        (s, c)
    }

    #[test]
    fn rom_blocks_switch_for_both_sides() {
        let (mut s, mut c) = setup();
        let at = |c: &Cartridge, addr: u32, want: usize| {
            assert_eq!(c.rom_offset(addr), Some(want), "{addr:#08x}");
            assert_eq!(c.read_rom(addr), c.rom[want], "{addr:#08x}");
        };
        // Reset: the first 4 MiB in order.
        at(&c, 0x00_8000, 0);
        at(&c, 0x1F_FFFF, 0x0F_FFFF);
        at(&c, 0x20_8000, 0x10_0000);
        at(&c, 0x80_8000, 0x20_0000);
        at(&c, 0xBF_FFFF, 0x3F_FFFF);
        at(&c, 0xC0_1234, 0x00_1234);
        at(&c, 0xF5_1234, 0x35_1234);
        // Without bit 7 only the whole-bank view moves.
        s.snes_write(&mut c, 0x2222, 0x06);
        at(&c, 0xE1_0002, 0x61_0002);
        at(&c, 0x80_8000, 0x20_0000);
        s.snes_write(&mut c, 0x2222, 0x86);
        at(&c, 0x81_8003, 0x60_8003);
        assert_eq!(read(&mut s, &mut c, 0x81_8003), c.rom[0x60_8003]);
        for addr in [0x40_0000, 0x70_8000, 0x7E_0000, 0x00_7FFF] {
            assert_eq!(c.rom_offset(addr), None);
        }
    }

    #[test]
    fn work_ram_windows_and_write_protection() {
        let (mut s, mut c) = setup();
        // I-RAM is at $3000 for both, and at $0000 for the chip.
        s.snes_write(&mut c, 0x3123, 7);
        assert_eq!(read(&mut s, &mut c, 0x0123), 7);
        assert_eq!(s.snes_read(&c, 0x80_3123, 0), Some(7));
        assert_eq!(s.snes_read(&c, 0x0123, 0), None, "that is the console's own RAM");
        // Each side has its own BW-RAM page at $6000.
        s.snes_write(&mut c, 0x2224, 1);
        write(&mut s, &mut c, 0x2225, &[2]);
        s.snes_write(&mut c, 0x6005, 0x11);
        write(&mut s, &mut c, 0x6005, &[0x22]);
        assert_eq!((c.sram[0x2005], c.sram[0x4005]), (0x11, 0x22));
        assert_eq!(read(&mut s, &mut c, 0x40_2005), 0x11);
        assert_eq!(s.snes_read(&c, 0x40_4005, 0), Some(0x22));
        // Protection holds while neither side has writing on.
        s.snes_write(&mut c, 0x2228, 2); // the first 1 KiB
        s.snes_write(&mut c, 0x2226, 0);
        s.snes_write(&mut c, 0x40_03FF, 9);
        s.snes_write(&mut c, 0x40_0400, 9);
        assert_eq!((c.sram[0x3FF], c.sram[0x400]), (0, 9));
        write(&mut s, &mut c, 0x2227, &[0x80]);
        s.snes_write(&mut c, 0x40_03FF, 9);
        assert_eq!(c.sram[0x3FF], 9);
        // I-RAM: one bit for each 256 bytes.
        write(&mut s, &mut c, 0x222A, &[0xFD]);
        write(&mut s, &mut c, 0x00FF, &[1, 1]);
        assert_eq!((s.chip.iram[0xFF], s.chip.iram[0x100]), (1, 0));
    }

    #[test]
    fn bitmap_view_of_save_ram() {
        let (mut s, mut c) = setup();
        write(&mut s, &mut c, 0x60_0000, &[0x1, 0x2, 0xF3]);
        assert_eq!(c.sram[..2], [0x21, 0x03], "two pixels to a byte");
        write(&mut s, &mut c, 0x223F, &[0x80]);
        assert_eq!([0, 1, 2, 3].map(|i| read(&mut s, &mut c, 0x60_0000 + i)), [1, 0, 2, 0]);
        // The $6000 window onto the same view.
        write(&mut s, &mut c, 0x2225, &[0x81]);
        write(&mut s, &mut c, 0x6001, &[3]);
        assert_eq!(c.sram[0x800], 0x0C);
    }

    #[test]
    fn arithmetic() {
        let (mut s, mut c) = setup();
        let mut calc = |mode: u8, a: i16, b: u16| {
            write(&mut s, &mut c, 0x2250, &[mode]);
            write(&mut s, &mut c, 0x2251, &a.to_le_bytes());
            write(&mut s, &mut c, 0x2253, &b.to_le_bytes());
            (0..5).fold(0u64, |v, i| v | (read(&mut s, &mut c, 0x2306 + i) as u64) << (8 * i))
        };
        assert_eq!(calc(0, -300, 200) as u32 as i32, -60_000);
        assert_eq!(calc(1, 1000, 7), 6 << 16 | 142);
        assert_eq!(calc(1, -7, 3), 2 << 16 | 0xFFFD, "-7 = 3 * -3 + 2");
        assert_eq!(calc(1, 5, 0), 0);
        // Sums keep adding until $2250 is written again.
        assert_eq!(calc(2, 30_000, 30_000), 900_000_000);
        for n in 2..=5 {
            write(&mut s, &mut c, 0x2253, &30_000u16.to_le_bytes());
            assert_eq!(s.chip.result, n * 900_000_000, "the first operand stays");
        }
        assert_eq!(read(&mut s, &mut c, 0x230B), 0);
    }

    #[test]
    fn bit_stream() {
        let (mut s, mut c) = setup();
        c.rom[0x1000..0x1004].copy_from_slice(&[0b1110_0101, 0x5A, 0xC3, 0x0F]);
        write(&mut s, &mut c, 0x2259, &[0x00, 0x90, 0x00]);
        assert_eq!(read(&mut s, &mut c, 0x230C), 0b1110_0101);
        write(&mut s, &mut c, 0x2258, &[3]); // on by three bits at once
        assert_eq!(read(&mut s, &mut c, 0x230C), 0b0101_1100);
        // Automatic: on by the length after each read of the high byte.
        write(&mut s, &mut c, 0x2259, &[0x00, 0x90, 0x00]);
        write(&mut s, &mut c, 0x2258, &[0x80 | 12]);
        assert_eq!(read(&mut s, &mut c, 0x230D), 0x5A);
        assert_eq!(read(&mut s, &mut c, 0x230C), 0x35);
        assert_eq!(read(&mut s, &mut c, 0x230D), 0xFC);
    }

    #[test]
    fn dma_copies_and_raises_its_flag() {
        let (mut s, mut c) = setup();
        // ROM to I-RAM starts at $2236.
        write(&mut s, &mut c, 0x2230, &[0x80, 0]);
        write(&mut s, &mut c, 0x2238, &[4, 0]);
        write(&mut s, &mut c, 0x2232, &[0x10, 0x80, 0xC1]);
        write(&mut s, &mut c, 0x2235, &[0x40, 0x00]);
        assert_eq!(s.chip.iram[0x40..0x45], [&c.rom[0x1_8010..0x1_8014], &[0]].concat()[..]);
        assert_eq!(read(&mut s, &mut c, 0x2301) & 0xF0, OWN_DMA);
        // I-RAM to BW-RAM at $2237.
        write(&mut s, &mut c, 0x2230, &[0x86]);
        write(&mut s, &mut c, 0x2238, &[2, 0]);
        write(&mut s, &mut c, 0x2232, &[0x41, 0x00, 0x00, 0x00, 0x11, 0x40]);
        assert_eq!(c.sram[0x1100..0x1103], [c.rom[0x1_8011], c.rom[0x1_8012], 0]);
    }

    /// The colour of a pixel in 4bpp tile data.
    fn tile_pixel(tile: &[u8], x: usize, y: usize) -> u8 {
        (0..4).fold(0, |v, p| v | (tile[y * 2 + p / 2 * 16 + p % 2] >> (7 - x) & 1) << p)
    }

    #[test]
    fn bitmaps_convert_to_tiles() {
        let (mut s, mut c) = setup();
        let color = |x: usize, y: usize| ((x * 3 + y * 5) & 15) as u8;
        // Type 1: a 16-pixel-wide, 16-line bitmap in BW-RAM at $1000.
        for y in 0..16 {
            for x in 0..8 {
                c.sram[0x1000 + y * 8 + x] = color(2 * x, y) | color(2 * x + 1, y) << 4;
            }
        }
        write(&mut s, &mut c, 0x2230, &[0xB0, 1 << 2 | 1]); // two tiles across, 4bpp
        write(&mut s, &mut c, 0x2232, &[0x00, 0x10, 0x40]);
        write(&mut s, &mut c, 0x2235, &[0x00, 0x04]);
        assert_eq!(s.snes_read(&c, 0x2300, 0).unwrap() & 0x20, 0x20, "ready for the console's DMA");
        let tiles: Vec<u8> = (0..128).map(|i| s.snes_read(&c, 0x40_1000 + i, 0).unwrap()).collect();
        for y in 0..16 {
            for x in 0..16 {
                let tile = &tiles[(y / 8 * 2 + x / 8) * 32..][..32];
                assert_eq!(tile_pixel(tile, x % 8, y % 8), color(x, y), "({x}, {y})");
            }
        }
        write(&mut s, &mut c, 0x2231, &[0x80]);
        assert_eq!(s.snes_read(&c, 0x40_1000, 0), Some(c.sram[0x1000]), "ended");
        // Type 2: the program writes 16 lines of 8 pixels, two tiles.
        write(&mut s, &mut c, 0x2230, &[0xA0, 1]);
        write(&mut s, &mut c, 0x2235, &[0x00, 0x02]);
        for y in 0..16 {
            let line: Vec<u8> = (0..8).map(|x| color(x, y)).collect();
            write(&mut s, &mut c, if y % 2 == 0 { 0x2240 } else { 0x2248 }, &line);
        }
        for y in 0..16 {
            for x in 0..8 {
                let tile = &s.chip.iram[0x200 + y / 8 * 32..][..32];
                assert_eq!(tile_pixel(tile, x, y % 8), color(x, y), "({x}, {y})");
            }
        }
    }

    #[test]
    fn timer_goes_off_where_it_is_set() {
        let (mut s, mut c) = setup();
        let mut first = |s: &mut Sa1, mode: u8, h: u16, v: u16| {
            write(s, &mut c, 0x2210, &[mode, 0]);
            write(s, &mut c, 0x2212, &h.to_le_bytes());
            write(s, &mut c, 0x2214, &v.to_le_bytes());
            write(s, &mut c, 0x220B, &[0xFF]);
            // One cycle at a time against one long wait.
            let n = (1..600_000).find(|_| s.chip.tick(1)).unwrap();
            let again = (1..600_000).find(|_| s.chip.tick(1)).unwrap();
            assert_eq!(s.chip.own_flags, OWN_TIMER);
            (n, again)
        };
        assert_eq!(first(&mut s, 1, 100, 0), (200, 682));
        assert_eq!(first(&mut s, 2, 100, 3), (3 * 682, 682 * 262));
        assert_eq!(first(&mut s, 3, 100, 3), (3 * 682 + 200, 682 * 262));
        assert_eq!(first(&mut s, 0x83, 1, 2), (2 * 1024 + 2, 1024 * 512));
    }
}
