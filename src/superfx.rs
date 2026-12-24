//! The SuperFX cartridge chip (GSU), as in Star Fox: a fast 16-bit processor
//! that draws into its own RAM, which the console then copies to the screen.
//!
//! The instructions, the caches and their timing follow ares
//! (`ares/component/processor/gsu` and `ares/sfc/coprocessor/superfx`, see
//! THIRD_PARTY.md). The chip and the console share the ROM and the RAM (here
//! `Cartridge::sram`); `SCMR` says who has them. A chip that needs what the
//! console has waits: the instruction is undone and tried again later.
//!
//! Time is counted in clocks of 21.477 MHz, six for each cycle of the CPU.

use crate::cartridge::Cartridge;
use crate::state::{Reader, Writer};

/// Chip clocks in a CPU cycle.
const CLOCKS: i32 = 6;

// Status register bits.
const Z: u16 = 1 << 1;
const CY: u16 = 1 << 2;
const S: u16 = 1 << 3;
const OV: u16 = 1 << 4;
/// The chip runs.
const GO: u16 = 1 << 5;
/// The ROM buffer is being filled.
const R: u16 = 1 << 6;
const ALT1: u16 = 1 << 8;
const ALT2: u16 = 1 << 9;
/// WITH came before.
const B: u16 = 1 << 12;
const IRQ: u16 = 1 << 15;
/// The bits that exist.
const STATUS: u16 = 0x9F7E;

// Screen mode bits: who has the ROM and the RAM.
const ROM_ON: u8 = 0x10;
const RAM_ON: u8 = 0x08;

// Plot option bits.
const TRANSPARENT: u8 = 1;
const DITHER: u8 = 2;
const HIGH_NIBBLE: u8 = 4;
const FREEZE_HIGH: u8 = 8;
const OBJ: u8 = 16;

/// Eight pixels of one row of a tile, on their way to RAM.
#[derive(Clone, Copy, Debug, Default)]
struct Pixels {
    /// Y * 32 + the column of tiles.
    at: u16,
    /// Which pixels are set; bit 7 is the leftmost.
    set: u8,
    data: [u8; 8],
}

/// Everything an instruction can change, but the instruction cache and RAM:
/// doing those twice does no harm.
#[derive(Clone, Copy, Debug, Default)]
struct Core {
    r: [u16; 16],
    /// The instruction wrote R15: do not step to the next byte.
    jumped: bool,
    /// The instruction wrote R14: fetch the byte there from ROM.
    aimed: bool,
    /// The byte fetched ahead.
    pipe: u8,
    sfr: u16,
    /// The registers FROM and TO chose.
    from: u8,
    to: u8,
    /// Program, ROM data and RAM data banks.
    pbr: u8,
    rombr: u8,
    rambr: u8,
    /// Where the instruction cache starts.
    cbr: u16,
    /// Screen base and mode, colour, plot options.
    scbr: u8,
    scmr: u8,
    colr: u8,
    por: u8,
    bramr: u8,
    cfgr: u8,
    /// 21 MHz instead of 10.7.
    fast: bool,
    /// The last RAM address used, for SBK.
    last: u16,
    /// ROM buffer: the clocks until the byte at R14 is there.
    rom_wait: i32,
    rom_data: u8,
    /// RAM buffer: the clocks until the byte is written.
    ram_wait: i32,
    ram_at: u16,
    ram_data: u8,
    pixels: [Pixels; 2],
}

#[derive(Clone, Debug)]
pub struct SuperFx {
    core: Core,
    cache: [u8; 512],
    /// Which 16-byte lines of the cache are filled.
    valid: u32,
    /// The clocks left to run; below 0 after a long instruction.
    clocks: i32,
    /// The instruction met memory that the console has.
    blocked: bool,
}

impl Default for SuperFx {
    fn default() -> Self {
        let blank = Pixels { at: 0xFFFF, ..Pixels::default() };
        Self {
            core: Core { pipe: 1, pixels: [blank; 2], ..Core::default() },
            cache: [0; 512],
            valid: 0,
            clocks: 0,
            blocked: false,
        }
    }
}

/// The chip at work on its cartridge.
struct Gsu<'a> {
    chip: &'a mut SuperFx,
    cart: &'a mut Cartridge,
}

impl SuperFx {
    /// Whether the chip runs. While it does not, nothing in it changes.
    pub fn running(&self) -> bool {
        self.core.sfr & GO != 0
    }

    /// The IRQ line to the console.
    pub fn irq(&self) -> bool {
        self.core.sfr & IRQ != 0 && self.core.cfgr & 0x80 == 0
    }

    /// The chip has the ROM, and the console reads something else there.
    pub fn has_rom(&self) -> bool {
        self.running() && self.core.scmr & ROM_ON != 0
    }

    /// Run for `cycles` CPU cycles, or only until the chip stops; returns
    /// the cycles it ran.
    pub fn run(&mut self, cart: &mut Cartridge, cycles: u32) -> u32 {
        self.clocks += cycles as i32 * CLOCKS;
        let mut gsu = Gsu { chip: self, cart };
        while gsu.chip.clocks > 0 {
            if !gsu.chip.running() {
                let left = std::mem::take(&mut gsu.chip.clocks);
                return cycles - (left / CLOCKS) as u32;
            }
            if !gsu.instruction() {
                gsu.chip.clocks = 0;
            }
        }
        cycles
    }

    /// A read by the console, unless plain ROM or RAM answers it.
    pub fn snes_read(&mut self, addr: u32, open_bus: u8) -> Option<u8> {
        let (bank, off) = (addr >> 16 & 0x7F, addr as u16);
        let system = bank < 0x40;
        if system && (0x3000..0x3500).contains(&off) {
            return Some(self.register(off & 0x3FF));
        }
        if (system && off >= 0x8000) || (0x40..0x60).contains(&bank) {
            // Vectors to handlers in work RAM, whatever the address.
            let vector = match off & 15 {
                4 => 0x04,
                10 => 0x08,
                14 => 0x0C,
                n => n as u8 & 1,
            };
            return self.has_rom().then_some(vector);
        }
        let ram = (system && (0x6000..0x8000).contains(&off)) || (0x60..0x7E).contains(&bank) || addr >= 0xFE_0000;
        (ram && self.running() && self.core.scmr & RAM_ON != 0).then_some(open_bus)
    }

    /// Offer a write by the console; true when a register took it.
    pub fn snes_write(&mut self, cart: &mut Cartridge, addr: u32, value: u8) -> bool {
        let off = addr as u16;
        if addr & 0x40_0000 != 0 || !(0x3000..0x3500).contains(&off) {
            return false;
        }
        let c = &mut self.core;
        match off & 0x3FF {
            reg @ 0x00..=0x1F => {
                let n = reg as usize >> 1;
                let mut bytes = c.r[n].to_le_bytes();
                bytes[reg as usize & 1] = value;
                c.r[n] = u16::from_le_bytes(bytes);
                if n == 14 {
                    c.fill_rom_buffer();
                }
                if reg == 0x1F {
                    c.sfr |= GO;
                }
            }
            0x30 => {
                let was = c.sfr & GO;
                c.sfr = c.sfr & 0xFF00 | value as u16;
                if was != 0 && c.sfr & GO == 0 {
                    c.cbr = 0;
                    self.valid = 0;
                }
            }
            0x31 => c.sfr = c.sfr & 0xFF | (value as u16) << 8,
            0x33 => c.bramr = value & 1,
            0x34 => {
                c.pbr = value & 0x7F;
                self.valid = 0;
            }
            0x37 => c.cfgr = value,
            0x38 => c.scbr = value,
            0x39 => c.fast = value & 1 != 0,
            0x3A => c.scmr = value,
            reg @ 0x100..=0x2FF => {
                let at = (reg - 0x100).wrapping_add(c.cbr) as usize & 511;
                self.cache[at] = value;
                if at & 15 == 15 {
                    self.valid |= 1 << (at >> 4);
                }
            }
            _ => {}
        }
        // Nothing moves in a chip that stands still, so finish now.
        if !self.running() {
            Gsu { chip: self, cart }.settle();
            self.clocks = 0;
        }
        true
    }

    fn register(&mut self, reg: u16) -> u8 {
        let c = &mut self.core;
        match reg {
            0x00..=0x1F => c.r[reg as usize >> 1].to_le_bytes()[reg as usize & 1],
            0x30 => (c.sfr & STATUS) as u8,
            0x31 => {
                let v = (c.sfr & STATUS) >> 8;
                c.sfr &= !IRQ;
                v as u8
            }
            0x34 => c.pbr,
            0x36 => c.rombr,
            0x3B => 4, // the chip's version
            0x3C => c.rambr,
            0x3E => c.cbr as u8,
            0x3F => (c.cbr >> 8) as u8,
            0x100..=0x2FF => self.cache[(reg - 0x100).wrapping_add(c.cbr) as usize & 511],
            _ => 0,
        }
    }

    pub fn save(&self, w: &mut Writer) {
        let c = &self.core;
        w.u16s(&c.r);
        for v in [c.pipe, c.from, c.to, c.pbr, c.rombr, c.rambr, c.scbr, c.scmr, c.colr, c.por, c.bramr, c.cfgr] {
            w.u8(v);
        }
        w.u16s(&[c.sfr, c.cbr, c.last, c.ram_at]);
        w.bool(c.fast);
        w.bytes(&[c.rom_wait as u8, c.rom_data, c.ram_wait as u8, c.ram_data]);
        for p in &c.pixels {
            w.u16(p.at);
            w.u8(p.set);
            w.bytes(&p.data);
        }
        w.bytes(&self.cache);
        w.u32(self.valid);
        w.u32(self.clocks as u32);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        let mut c = Core::default();
        for v in &mut c.r {
            *v = r.u16()?;
        }
        for v in [
            &mut c.pipe, &mut c.from, &mut c.to, &mut c.pbr, &mut c.rombr, &mut c.rambr, &mut c.scbr,
            &mut c.scmr, &mut c.colr, &mut c.por, &mut c.bramr, &mut c.cfgr,
        ] {
            *v = r.u8()?;
        }
        for v in [&mut c.sfr, &mut c.cbr, &mut c.last, &mut c.ram_at] {
            *v = r.u16()?;
        }
        c.fast = r.bool()?;
        c.rom_wait = r.u8()? as i32;
        c.rom_data = r.u8()?;
        c.ram_wait = r.u8()? as i32;
        c.ram_data = r.u8()?;
        for p in &mut c.pixels {
            p.at = r.u16()?;
            p.set = r.u8()?;
            p.data.copy_from_slice(r.bytes(8)?);
        }
        if c.from > 15 || c.to > 15 {
            return Err("damaged SuperFX state".into());
        }
        self.core = c;
        self.cache.copy_from_slice(r.bytes(512)?);
        self.valid = r.u32()?;
        // Never more than one CPU instruction's worth, nor a frame's debt.
        self.clocks = (r.u32()? as i32).clamp(-400_000, 400_000);
        self.blocked = false;
        Ok(())
    }
}

impl Core {
    fn flag(&mut self, bit: u16, on: bool) {
        self.sfr = if on { self.sfr | bit } else { self.sfr & !bit };
    }

    fn is(&self, bit: u16) -> bool {
        self.sfr & bit != 0
    }

    fn sign_zero(&mut self, v: u16) {
        self.flag(S, v & 0x8000 != 0);
        self.flag(Z, v == 0);
    }

    /// Clocks for a memory access.
    fn access(&self) -> i32 {
        if self.fast { 5 } else { 6 }
    }

    fn fill_rom_buffer(&mut self) {
        self.sfr |= R;
        self.rom_wait = self.access();
    }

    fn set(&mut self, n: usize, v: u16) {
        self.r[n] = v;
        match n {
            14 => self.aimed = true,
            15 => self.jumped = true,
            _ => {}
        }
    }

    fn src(&self) -> u16 {
        self.r[self.from as usize]
    }

    /// Write the result, with its sign and zero flags.
    fn result(&mut self, v: u16) {
        self.set(self.to as usize, v);
        self.sign_zero(v);
    }

    /// What COLOR and GETC make of a byte.
    fn color(&self, v: u8) -> u8 {
        match self.por {
            p if p & HIGH_NIBBLE != 0 => self.colr & 0xF0 | v >> 4,
            p if p & FREEZE_HIGH != 0 => self.colr & 0xF0 | v & 0x0F,
            _ => v,
        }
    }

    /// The bits per pixel, and where in RAM the tile row that holds a pixel is.
    fn tile_row(&self, x: u8, y: u8) -> (usize, u32) {
        let (x, y) = (x as u32, y as u32);
        let height = if self.por & OBJ != 0 { 3 } else { self.scmr >> 4 & 2 | self.scmr >> 2 & 1 };
        let column = x >> 3;
        let tile = match height {
            0 => column * 16 + (y >> 3),
            1 => column * 20 + (y >> 3),
            2 => column * 24 + (y >> 3),
            _ => (y & 0x80) << 2 | (x & 0x80) << 1 | (y & 0x78) << 1 | (x & 0x78) >> 3,
        };
        let depth = [2, 4, 4, 8][self.scmr as usize & 3];
        (depth, tile * (depth as u32 * 8) + ((self.scbr as u32) << 10) + (y & 7) * 2)
    }
}

impl Gsu<'_> {
    /// Let time pass; the ROM and RAM buffers finish on their own.
    fn step(&mut self, clocks: i32) {
        self.chip.clocks -= clocks;
        let c = &mut self.chip.core;
        if c.rom_wait > 0 {
            c.rom_wait = (c.rom_wait - clocks).max(0);
            if c.rom_wait == 0 {
                c.sfr &= !R;
                let at = (c.rombr as u32) << 16 | c.r[14] as u32;
                self.chip.core.rom_data = self.read(at);
            }
        }
        let c = &mut self.chip.core;
        if c.ram_wait > 0 {
            c.ram_wait = (c.ram_wait - clocks).max(0);
            if c.ram_wait == 0 {
                let (at, data) = ((c.rambr as u32) << 16 | c.ram_at as u32, c.ram_data);
                self.ram_write(at, data);
            }
        }
    }

    fn sync_rom(&mut self) {
        let wait = self.chip.core.rom_wait;
        if wait > 0 {
            self.step(wait);
        }
    }

    fn sync_ram(&mut self) {
        let wait = self.chip.core.ram_wait;
        if wait > 0 {
            self.step(wait);
        }
    }

    /// Empty the buffers of a chip that stopped, where it may.
    fn settle(&mut self) {
        let c = &self.chip.core;
        if c.scmr & ROM_ON != 0 {
            self.sync_rom();
        }
        if self.chip.core.scmr & RAM_ON != 0 {
            self.sync_ram();
        }
    }

    fn read(&mut self, addr: u32) -> u8 {
        let index = match addr >> 16 {
            bank @ 0x00..=0x3F => bank << 15 | addr & 0x7FFF,
            0x40..=0x5F => addr & 0x1F_FFFF,
            0x70 | 0x71 => return self.ram_read(addr),
            _ => return 0,
        };
        if self.chip.core.scmr & ROM_ON == 0 {
            self.chip.blocked = true;
            return 0;
        }
        self.cart.rom_byte(index)
    }

    fn ram_index(&mut self, at: u32) -> usize {
        self.chip.blocked |= self.chip.core.scmr & RAM_ON == 0;
        // Its size is a power of two.
        at as usize & 0x1_FFFF & (self.cart.sram.len() - 1)
    }

    fn ram_read(&mut self, at: u32) -> u8 {
        let i = self.ram_index(at);
        self.cart.sram[i]
    }

    fn ram_write(&mut self, at: u32, value: u8) {
        let i = self.ram_index(at);
        if !self.chip.blocked {
            self.cart.sram[i] = value;
        }
    }

    fn load(&mut self, at: u16) -> u8 {
        self.sync_ram();
        self.ram_read((self.chip.core.rambr as u32) << 16 | at as u32)
    }

    fn load_word(&mut self, at: u16) -> u16 {
        self.chip.core.last = at;
        u16::from_le_bytes([self.load(at), self.load(at ^ 1)])
    }

    fn store(&mut self, at: u16, value: u8) {
        self.sync_ram();
        let c = &mut self.chip.core;
        c.ram_wait = c.access();
        c.ram_at = at;
        c.ram_data = value;
    }

    fn store_word(&mut self, at: u16, value: u16) {
        self.chip.core.last = at;
        self.store(at, value as u8);
        self.store(at ^ 1, (value >> 8) as u8);
    }

    fn rom_buffer(&mut self) -> u8 {
        self.sync_rom();
        self.chip.core.rom_data
    }

    /// Fetch the byte at `at` in the program bank.
    fn fetch(&mut self, at: u16) -> u8 {
        let c = &self.chip.core;
        let (bank, fast) = ((c.pbr as u32) << 16, c.fast);
        let offset = at.wrapping_sub(c.cbr);
        if offset < 512 {
            let line = offset as usize >> 4;
            if self.chip.valid >> line & 1 != 0 {
                self.step(if fast { 1 } else { 2 });
            } else {
                let from = c.cbr.wrapping_add(offset & 0xFFF0) & 0xFFF0;
                let time = c.access();
                for i in 0..16 {
                    self.step(time);
                    self.chip.cache[line << 4 | i] = self.read(bank | (from as u32 + i as u32));
                }
                if !self.chip.blocked {
                    self.chip.valid |= 1 << line;
                }
            }
            return self.chip.cache[offset as usize];
        }
        if bank < 0x60_0000 { self.sync_rom() } else { self.sync_ram() }
        self.step(self.chip.core.access());
        self.read(bank | at as u32)
    }

    /// The next byte of the instruction.
    fn operand(&mut self) -> u8 {
        let c = &mut self.chip.core;
        c.r[15] = c.r[15].wrapping_add(1);
        let (value, at) = (c.pipe, c.r[15]);
        self.chip.core.pipe = self.fetch(at);
        value
    }

    fn operand_word(&mut self) -> u16 {
        u16::from_le_bytes([self.operand(), self.operand()])
    }

    /// Put a row of pixels into RAM, a bit plane at a time.
    fn flush(&mut self, i: usize) {
        let p = self.chip.core.pixels[i];
        if p.set == 0 {
            return;
        }
        let (depth, at) = self.chip.core.tile_row((p.at << 3) as u8, (p.at >> 5) as u8);
        let time = self.chip.core.access();
        for plane in 0..depth {
            let at = at + (plane as u32 >> 1 << 4) + (plane as u32 & 1);
            let mut data = (0..8).fold(0, |bits, x| bits | (p.data[x] >> plane & 1) << x);
            if p.set != 0xFF {
                self.step(time);
                data = data & p.set | self.ram_read(at) & !p.set;
            }
            self.step(time);
            self.ram_write(at, data);
        }
        self.chip.core.pixels[i].set = 0;
    }

    /// Hand the row being drawn on, to be written while the next is drawn.
    fn next_row(&mut self) {
        self.flush(1);
        let pixels = &mut self.chip.core.pixels;
        pixels[1] = pixels[0];
        pixels[0].set = 0;
    }

    fn plot(&mut self, x: u8, y: u8) {
        let c = &self.chip.core;
        let deep = c.scmr & 3 == 3;
        if c.por & TRANSPARENT == 0 {
            let seen = if deep && c.por & FREEZE_HIGH == 0 { c.colr } else { c.colr & 0x0F };
            if seen == 0 {
                return;
            }
        }
        let mut color = c.colr;
        if c.por & DITHER != 0 && !deep {
            color = if (x ^ y) & 1 != 0 { color >> 4 } else { color & 0x0F };
        }
        let at = (y as u16) << 5 | x as u16 >> 3;
        if at != c.pixels[0].at {
            self.next_row();
            self.chip.core.pixels[0].at = at;
        }
        let row = &mut self.chip.core.pixels[0];
        let x = x & 7 ^ 7;
        row.data[x as usize] = color;
        row.set |= 1 << x;
        if row.set == 0xFF {
            self.next_row();
        }
    }

    fn read_pixel(&mut self, x: u8, y: u8) -> u8 {
        self.flush(1);
        self.flush(0);
        let (depth, at) = self.chip.core.tile_row(x, y);
        let time = self.chip.core.access();
        (0..depth).fold(0, |color, plane| {
            self.step(time);
            let bits = self.ram_read(at + (plane as u32 >> 1 << 4) + (plane as u32 & 1));
            color | (bits >> (x & 7 ^ 7) & 1) << plane
        })
    }

    /// Run one instruction; false when it has to wait for the console.
    fn instruction(&mut self) -> bool {
        let shared = ROM_ON | RAM_ON;
        if self.chip.core.scmr & shared == shared {
            self.execute();
            return true;
        }
        let before = self.chip.core;
        self.execute();
        if self.chip.blocked {
            self.chip.blocked = false;
            self.chip.core = before;
            return false;
        }
        true
    }

    fn execute(&mut self) {
        let op = self.chip.core.pipe;
        let at = self.chip.core.r[15];
        self.chip.core.pipe = self.fetch(at);
        self.chip.core.jumped = false;
        self.perform(op);
        let c = &mut self.chip.core;
        if std::mem::take(&mut c.aimed) {
            c.fill_rom_buffer();
        }
        if !std::mem::take(&mut c.jumped) {
            c.r[15] = c.r[15].wrapping_add(1);
        }
    }

    fn branch(&mut self, take: bool) {
        let by = self.operand() as i8;
        if take {
            let c = &mut self.chip.core;
            c.set(15, c.r[15].wrapping_add_signed(by as i16));
        }
    }

    #[inline(always)]
    fn perform(&mut self, op: u8) {
        let n = op as usize & 15;
        let c = &mut self.chip.core;
        let (alt1, alt2) = (c.is(ALT1), c.is(ALT2));
        // The second operand: a register, or its number.
        let other = if alt2 { n as u16 } else { c.r[n] };
        match op {
            // STOP
            0x00 => {
                self.settle();
                let c = &mut self.chip.core;
                if c.cfgr & 0x80 == 0 {
                    c.sfr |= IRQ;
                }
                c.sfr &= !GO;
                c.pipe = 1;
            }
            // NOP
            0x01 => {}
            // CACHE
            0x02 => {
                let base = c.r[15] & 0xFFF0;
                if c.cbr != base {
                    c.cbr = base;
                    self.chip.valid = 0;
                }
            }
            // LSR
            0x03 => {
                let v = c.src();
                c.flag(CY, v & 1 != 0);
                c.result(v >> 1);
            }
            // ROL
            0x04 => {
                let v = c.src();
                let low = c.is(CY) as u16;
                c.flag(CY, v & 0x8000 != 0);
                c.result(v << 1 | low);
            }
            // BRA, then BGE to BVS. A branch keeps the prefixes.
            0x05..=0x0F => {
                let take = match op {
                    0x05 => true,
                    0x06 => c.is(S) == c.is(OV),
                    0x07 => c.is(S) != c.is(OV),
                    0x08 => !c.is(Z),
                    0x09 => c.is(Z),
                    0x0A => !c.is(S),
                    0x0B => c.is(S),
                    0x0C => !c.is(CY),
                    0x0D => c.is(CY),
                    0x0E => !c.is(OV),
                    _ => c.is(OV),
                };
                return self.branch(take);
            }
            // TO, or MOVE after WITH
            0x10..=0x1F => {
                if !c.is(B) {
                    c.to = n as u8;
                    return;
                }
                c.set(n, c.src());
            }
            // WITH
            0x20..=0x2F => {
                c.from = n as u8;
                c.to = n as u8;
                c.sfr |= B;
                return;
            }
            // STW, STB
            0x30..=0x3B => {
                let (at, v) = (c.r[n], c.src());
                if alt1 {
                    c.last = at;
                    self.store(at, v as u8);
                } else {
                    self.store_word(at, v);
                }
            }
            // LOOP
            0x3C => {
                let left = c.r[12].wrapping_sub(1);
                c.r[12] = left;
                c.sign_zero(left);
                if left != 0 {
                    c.set(15, c.r[13]);
                }
            }
            // ALT1, ALT2, ALT3
            0x3D..=0x3F => {
                c.sfr = c.sfr & !B | (op as u16 - 0x3C) << 8;
                return;
            }
            // LDW, LDB
            0x40..=0x4B => {
                let at = c.r[n];
                let v = if alt1 {
                    c.last = at;
                    self.load(at) as u16
                } else {
                    self.load_word(at)
                };
                let c = &mut self.chip.core;
                c.set(c.to as usize, v);
            }
            // PLOT, RPIX
            0x4C => {
                let (x, y) = (c.r[1] as u8, c.r[2] as u8);
                if alt1 {
                    let v = self.read_pixel(x, y);
                    self.chip.core.result(v as u16);
                } else {
                    self.plot(x, y);
                    let c = &mut self.chip.core;
                    c.r[1] = c.r[1].wrapping_add(1);
                }
            }
            // SWAP
            0x4D => c.result(c.src().swap_bytes()),
            // COLOR, CMODE
            0x4E => {
                let v = c.src() as u8;
                if alt1 { c.por = v & 0x1F } else { c.colr = c.color(v) }
            }
            // NOT
            0x4F => c.result(!c.src()),
            // ADD, ADC
            0x50..=0x5F => {
                let a = c.src();
                let sum = a as u32 + other as u32 + (alt1 && c.is(CY)) as u32;
                let v = sum as u16;
                c.flag(OV, !(a ^ other) & (other ^ v) & 0x8000 != 0);
                c.flag(CY, sum > 0xFFFF);
                c.result(v);
            }
            // SUB, SBC, SUB #, CMP
            0x60..=0x6F => {
                let a = c.src();
                let b = if alt1 { c.r[n] } else { other };
                let diff = a as i32 - b as i32 - (alt1 && !alt2 && !c.is(CY)) as i32;
                let v = diff as u16;
                c.flag(OV, (a ^ b) & (a ^ v) & 0x8000 != 0);
                c.flag(CY, diff >= 0);
                c.sign_zero(v);
                if !(alt1 && alt2) {
                    c.set(c.to as usize, v);
                }
            }
            // MERGE
            0x70 => {
                let v = c.r[7] & 0xFF00 | c.r[8] >> 8;
                c.set(c.to as usize, v);
                c.flag(OV, v & 0xC0C0 != 0);
                c.flag(S, v & 0x8080 != 0);
                c.flag(CY, v & 0xE0E0 != 0);
                c.flag(Z, v & 0xF0F0 != 0);
            }
            // AND, BIC
            0x71..=0x7F => c.result(c.src() & if alt1 { !other } else { other }),
            // MULT, UMULT
            0x80..=0x8F => {
                let a = c.src();
                c.result(if alt1 {
                    (a & 0xFF) * (other & 0xFF)
                } else {
                    (a as i8 as i16 * other as i8 as i16) as u16
                });
                if c.cfgr & 0x20 == 0 {
                    let time = if c.fast { 1 } else { 2 };
                    self.step(time);
                }
            }
            // SBK
            0x90 => {
                let (at, v) = (c.last, c.src());
                self.store_word(at, v);
            }
            // LINK
            0x91..=0x94 => c.r[11] = c.r[15].wrapping_add(n as u16),
            // SEX
            0x95 => c.result(c.src() as i8 as u16),
            // ASR, DIV2
            0x96 => {
                let v = c.src();
                c.flag(CY, v & 1 != 0);
                // DIV2 makes 0 of -1.
                c.result(if alt1 && v == 0xFFFF { 0 } else { (v as i16 >> 1) as u16 });
            }
            // ROR
            0x97 => {
                let v = c.src();
                let high = (c.is(CY) as u16) << 15;
                c.flag(CY, v & 1 != 0);
                c.result(high | v >> 1);
            }
            // JMP, LJMP
            0x98..=0x9D => {
                if alt1 {
                    c.pbr = c.r[n] as u8 & 0x7F;
                    let to = c.src();
                    c.set(15, to);
                    c.cbr = to & 0xFFF0;
                    self.chip.valid = 0;
                } else {
                    c.set(15, c.r[n]);
                }
            }
            // LOB: the sign is bit 7
            0x9E => {
                let v = c.src() & 0xFF;
                c.result(v);
                c.flag(S, v & 0x80 != 0);
            }
            // FMULT, LMULT
            0x9F => {
                let product = c.src() as i16 as i32 * c.r[6] as i16 as i32;
                if alt1 {
                    c.r[4] = product as u16;
                }
                c.result((product >> 16) as u16);
                c.flag(CY, product & 0x8000 != 0);
                let time = if c.cfgr & 0x20 != 0 { 3 } else { 7 };
                let time = if c.fast { time } else { time * 2 };
                self.step(time);
            }
            // IBT, LMS, SMS
            0xA0..=0xAF => {
                let v = self.operand();
                if alt1 {
                    let v = self.load_word((v as u16) << 1);
                    self.chip.core.set(n, v);
                } else if alt2 {
                    let from = self.chip.core.r[n];
                    self.store_word((v as u16) << 1, from);
                } else {
                    self.chip.core.set(n, v as i8 as u16);
                }
            }
            // FROM, or MOVES after WITH
            0xB0..=0xBF => {
                if !c.is(B) {
                    c.from = n as u8;
                    return;
                }
                let v = c.r[n];
                c.result(v);
                c.flag(OV, v & 0x80 != 0);
            }
            // HIB: the sign is bit 7
            0xC0 => {
                let v = c.src() >> 8;
                c.result(v);
                c.flag(S, v & 0x80 != 0);
            }
            // OR, XOR
            0xC1..=0xCF => c.result(if alt1 { c.src() ^ other } else { c.src() | other }),
            // INC
            0xD0..=0xDE => {
                let v = c.r[n].wrapping_add(1);
                c.set(n, v);
                c.sign_zero(v);
            }
            // GETC, RAMB, ROMB
            0xDF => match (alt2, alt1) {
                (false, _) => {
                    let v = self.rom_buffer();
                    let c = &mut self.chip.core;
                    c.colr = c.color(v);
                }
                (true, false) => {
                    self.sync_ram();
                    let c = &mut self.chip.core;
                    c.rambr = c.src() as u8 & 1;
                }
                (true, true) => {
                    self.sync_rom();
                    let c = &mut self.chip.core;
                    c.rombr = c.src() as u8 & 0x7F;
                }
            },
            // DEC
            0xE0..=0xEE => {
                let v = c.r[n].wrapping_sub(1);
                c.set(n, v);
                c.sign_zero(v);
            }
            // GETB, GETBH, GETBL, GETBS
            0xEF => {
                let v = self.rom_buffer();
                let c = &mut self.chip.core;
                let old = c.src();
                let v = match (alt2, alt1) {
                    (false, false) => v as u16,
                    (false, true) => (v as u16) << 8 | old & 0xFF,
                    (true, false) => old & 0xFF00 | v as u16,
                    (true, true) => v as i8 as u16,
                };
                c.set(c.to as usize, v);
            }
            // IWT, LM, SM
            0xF0..=0xFF => {
                let v = self.operand_word();
                if alt1 {
                    let v = self.load_word(v);
                    self.chip.core.set(n, v);
                } else if alt2 {
                    let from = self.chip.core.r[n];
                    self.store_word(v, from);
                } else {
                    self.chip.core.set(n, v);
                }
            }
        }
        // The prefixes last for one instruction.
        let c = &mut self.chip.core;
        c.sfr &= !(B | ALT1 | ALT2);
        c.from = 0;
        c.to = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cartridge with 32 KiB of chip RAM and `code` at $01:8000.
    fn cart(code: &[u8]) -> Cartridge {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x7FC0..0x7FC4].copy_from_slice(b"TEST");
        rom[0x7FD5..0x7FD7].copy_from_slice(&[0x20, 0x13]);
        rom[0x7FFD] = 0x80;
        rom[0x8000..0x8000 + code.len()].copy_from_slice(code);
        Cartridge::from_image(&rom).unwrap()
    }

    /// Write the registers, then start at $01:8000.
    fn start(chip: &mut SuperFx, cart: &mut Cartridge, registers: &[(u32, u16)]) {
        chip.snes_write(cart, 0x3034, 1);
        chip.snes_write(cart, 0x303A, ROM_ON | RAM_ON | 1); // 4 bits per pixel, 128 high
        for &(n, v) in registers.iter().chain(&[(15, 0x8000)]) {
            chip.snes_write(cart, 0x3000 + n * 2, v as u8);
            chip.snes_write(cart, 0x3001 + n * 2, (v >> 8) as u8);
        }
    }

    fn done(code: &[u8], registers: &[(u32, u16)]) -> (SuperFx, Cartridge) {
        let (mut chip, mut cart) = (SuperFx::default(), cart(code));
        start(&mut chip, &mut cart, registers);
        let ran = chip.run(&mut cart, 10_000);
        assert!(!chip.running() && chip.irq() && ran < 10_000, "stopped after {ran}");
        (chip, cart)
    }

    #[test]
    fn arithmetic_and_flags() {
        // The low byte of the status after `code`, and R0.
        let run = |code: &[u8], registers: &[(u32, u16)]| {
            let (mut chip, _) = done(code, registers);
            (chip.core.r[0], chip.register(0x30) & 0x1E)
        };
        let (z, cy, s, ov) = (Z as u8, CY as u8, S as u8, OV as u8);
        assert_eq!(run(&[0x51], &[(0, 0x7FFF), (1, 1)]), (0x8000, s | ov), "ADD R1");
        assert_eq!(run(&[0x3E, 0x51], &[(0, 0xFFFF)]), (0, z | cy), "ADD #1");
        assert_eq!(run(&[0x61], &[(0, 1), (1, 2)]), (0xFFFF, s), "SUB R1 borrows");
        assert_eq!(run(&[0x3F, 0x61], &[(0, 5), (1, 5)]), (5, z | cy), "CMP R1 keeps R0");
        assert_eq!(run(&[0x81], &[(0, 0x01FF), (1, 0x0102)]), (0xFFFE, s), "MULT: -1 * 2");
        assert_eq!(run(&[0x3D, 0x9F], &[(0, 0x4000), (6, 0x4002)]), (0x1000, cy), "LMULT");
        let (chip, _) = done(&[0x3D, 0x9F], &[(0, 0x4000), (4, 7), (6, 0x4002)]);
        assert_eq!(chip.core.r[4], 0x8000, "its lower half");
        assert_eq!(run(&[0x3D, 0x96], &[(0, 0xFFFF)]), (0, z | cy), "DIV2 of -1");
        assert_eq!(run(&[0x9E], &[(0, 0x1280)]), (0x80, s), "LOB");
        // WITH R1; MOVE R0, R1, then FROM R1 TO R0 SWAP.
        assert_eq!(run(&[0x21, 0x10, 0xB1, 0x10, 0x4D], &[(1, 0x1234)]), (0x3412, 0), "SWAP");
    }

    /// The byte after a jump still runs, and LOOP counts R12 down.
    #[test]
    fn loops_and_the_delay_slot() {
        // IWT R12, #5; MOVE R13, R15; INC R0; LOOP; INC R1; STOP
        let (chip, _) = done(&[0xFC, 5, 0, 0x2F, 0x1D, 0xD0, 0x3C, 0xD1, 0x00], &[]);
        assert_eq!(chip.core.r[0..2], [5, 5]);
        // BRA over an INC R0, with INC R1 in the slot.
        let (chip, _) = done(&[0x05, 2, 0xD1, 0xD0, 0xD2, 0x00], &[]);
        assert_eq!(chip.core.r[0..3], [0, 1, 1]);
    }

    #[test]
    fn memory_goes_through_its_buffers() {
        // STW (R1); LDB (R2) into R3.
        let (chip, cart) = done(&[0x31, 0x13, 0x3D, 0x42, 0x00], &[(0, 0xABCD), (1, 0x100), (2, 0x101)]);
        assert_eq!(chip.core.r[3], 0xAB);
        assert_eq!(cart.sram[0x100..0x102], [0xCD, 0xAB]);
        // IBT R0, #1; ROMB; IWT R14, #$800D; then GETB into R4, INC R14, GETB
        // into R5; STOP; and the data.
        let code = [0xA0, 1, 0x3F, 0xDF, 0xFE, 0x0D, 0x80, 0x14, 0xEF, 0xDE, 0x15, 0xEF, 0x00, 0x88];
        let (chip, _) = done(&code, &[]);
        assert_eq!(chip.core.r[4..6], [0x88, 0x00]);
        // An odd address swaps the bytes; SBK writes back to it.
        let (_, cart) = done(&[0x11, 0x42, 0xD1, 0xB1, 0x90, 0x00], &[(2, 0x201)]);
        assert_eq!(cart.sram[0x200..0x202], [0, 1]);
    }

    /// PLOT puts the colour's bits into the planes of the pixel's tile, and
    /// RPIX reads them back.
    #[test]
    fn pixels_become_tiles() {
        // COLOR R0; PLOT; PLOT; then R1 back by 1 and RPIX into R5.
        let code = [0x4E, 0x4C, 0x4C, 0xE1, 0x15, 0x3D, 0x4C, 0x00];
        let (chip, cart) = done(&code, &[(0, 0x0A), (1, 9), (2, 19)]);
        assert_eq!((chip.core.r[1], chip.core.r[5]), (10, 0x0A));
        // Column 1, row 2, line 3; planes 1 and 3 have pixels 1 and 2.
        let line = (16 + 2) * 32 + 3 * 2;
        assert_eq!([0, 1, 16, 17].map(|p| cart.sram[line + p]), [0, 0x60, 0, 0x60]);
        assert_eq!(cart.sram.iter().filter(|&&b| b != 0).count(), 2);
        // Colour 0 covers what is there only when the options say so: draw
        // colour 10, then 0 over it, and read it.
        let over = |options: u16| {
            let code = [0xB3, 0x3D, 0x4E, 0x4E, 0x4C, 0xE1, 0xB4, 0x4E, 0x4C, 0xE1, 0x15, 0x3D, 0x4C, 0x00];
            done(&code, &[(0, 10), (3, options)]).0.core.r[5]
        };
        assert_eq!((over(0), over(TRANSPARENT as u16)), (10, 0));
    }

    /// Who has the ROM and the RAM decides what each side sees.
    #[test]
    fn the_console_and_the_chip_share_memory() {
        // INC R0; SM ($0010), R0; BRA to itself; NOP
        let (mut chip, mut cart) = (SuperFx::default(), cart(&[0xD0, 0x3E, 0xF0, 0x10, 0, 0x05, 0xFE, 0x01]));
        assert_eq!(chip.snes_read(0x00_8000, 7), None, "the console has them");
        start(&mut chip, &mut cart, &[]);
        chip.snes_write(&mut cart, 0x303A, ROM_ON);
        chip.run(&mut cart, 500);
        assert_eq!(cart.sram[0x10], 0, "the chip waits for the RAM");
        assert_eq!(chip.snes_read(0x70_0010, 7), None);
        assert_eq!([0xFFE4, 0xFFEA, 0xFFEE, 0xFFFF].map(|a| chip.snes_read(a, 7)), [4, 8, 12, 1].map(Some));
        assert_eq!(chip.snes_read(0x41_FFEA, 7), Some(8));
        chip.snes_write(&mut cart, 0x303A, ROM_ON | RAM_ON);
        chip.run(&mut cart, 500);
        assert_eq!(cart.sram[0x10], 1, "it went on, and did it once");
        assert_eq!([0x70_0010, 0x00_6010].map(|a| chip.snes_read(a, 7)), [Some(7); 2]);
        // Stopped from outside, it lets go.
        chip.snes_write(&mut cart, 0x3030, 0);
        assert_eq!((chip.snes_read(0x70_0010, 7), chip.snes_read(0xFFEA, 7)), (None, None));
        assert!(!chip.irq(), "only STOP asks for attention");
    }

    /// The console can put a program into the cache and run it there, without
    /// ROM or RAM.
    #[test]
    fn a_program_in_the_cache_needs_no_memory() {
        let (mut chip, mut cart) = (SuperFx::default(), cart(&[]));
        for i in 0..16 {
            chip.snes_write(&mut cart, 0x3100 + i, [0xD1, 0xD1, 0x00, 0x01][i.min(3) as usize]);
        }
        chip.snes_write(&mut cart, 0x301F, 0);
        chip.run(&mut cart, 100);
        assert_eq!((chip.running(), chip.core.r[1]), (false, 2));
        assert!(chip.irq());
        assert_eq!(chip.snes_read(0x3031, 0), Some(0x80));
        assert!(!chip.irq(), "reading the status ends it");
        // CFGR can mask it.
        chip.snes_write(&mut cart, 0x3037, 0x80);
        chip.snes_write(&mut cart, 0x301E, 0);
        chip.snes_write(&mut cart, 0x301F, 0);
        chip.run(&mut cart, 100);
        assert!(!chip.running() && !chip.irq());
    }
}
