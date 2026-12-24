//! The SNES machine: bus decode, WRAM, the CPU's memory-mapped registers
//! (PPU, APU ports, DMA, joypad, timers) and the per-scanline clock that
//! runs the CPU against the PPU.
//!
//! Timing model: the CPU is clocked by bus accesses. The bus counts each
//! access as one CPU cycle (~6 master clocks); the PPU advances scanline by
//! scanline, and within a scanline the machine tracks dots from the CPU's
//! cycle budget. That is enough for NMI, VBlank, H/V IRQs and HDMA, which is
//! what the vast majority of games use, without emulating every dot of
//! contention.

use crate::cartridge::{Cartridge, Mapping};
use crate::cheat::Code;
use crate::cpu::{Bus, Cpu};
use crate::apu::Apu;
use crate::cx4::Cx4;
use crate::dsp1::Dsp1;
use crate::sa1::Sa1;
use crate::sdd1::{self, Sdd1};
use crate::superfx::SuperFx;
use crate::ppu::{Ppu, SCREEN_W};

pub const CPU_HZ: f64 = 3_579_545.0;
/// Dots per scanline (340 + 1 for the short/long line), and lines per frame.
pub const DOTS_PER_LINE: u32 = 341;
pub const LINES_PER_FRAME: u32 = 262;
/// One dot is 4 master clocks; one CPU cycle is 6 master clocks.
/// So one scanline is 341*4/6 = 227.33 CPU cycles.
pub const CYCLES_PER_LINE: u32 = 227;
/// SPC700 cycles per CPU cycle: 32,040 samples of 32 cycles in the time of
/// 60.0988 frames as long as ours.
const APU_CLOCK: (u64, u64) = (181, 631);
/// CPU cycles in one NTSC frame (357368 master clocks / 6).
pub const CYCLES_PER_FRAME: u32 = 59_561;

/// The WDC/SNES interrupt controllers.
pub const RDNMI: u16 = 0x4210;
pub const TIMEUP: u16 = 0x4211;
pub const HVBJOY: u16 = 0x4212;

pub struct Machine {
    pub cpu: Cpu,
    pub ppu: Ppu,
    pub cart: Cartridge,
    pub wram: Vec<u8>,
    /// APU (SPC700) registers as seen by the CPU, plus the port state.
    pub apu: Apu,
    /// CPU/PPU-visible control registers $4200-$421F.
    pub nmitimen: u8,
    pub htime: u16,
    pub vtime: u16,
    pub nmi_flag: bool,
    /// The current instruction read `nmi_flag` just before it is set.
    nmi_flag_read: bool,
    /// TIMEUP. This is the CPU's IRQ line: `sync_interrupts` copies it.
    pub irq_flag: bool,
    /// A register write asked for an NMI; the CPU gets it after the
    /// instruction, so this is false between instructions.
    nmi_request: bool,
    pub in_vblank: bool,
    pub in_hblank: bool,
    pub joypad_read: bool,
    pub joy1: u16,
    pub joy2: u16,
    /// Bits already shifted out of each controller port ($4016/$4017).
    pub joy_index: [u8; 2],
    /// $4016 bit 0: while set, both controllers keep reloading.
    pub joy_strobe: bool,
    pub auto_joy: bool,

    /// Multiplier and divider: operands ($4202, $4204/5) and results
    /// (quotient $4214/5, product or remainder $4216/7).
    pub wrmpya: u8,
    pub wrdiv: u16,
    pub rddiv: u16,
    pub rdmpy: u16,

    // DMA
    pub dma: [DmaChannel; 8],
    pub hdma_enable: u8,
    pub dma_active: bool,

    // Timing
    pub cycles_this_frame: u32,
    pub scanline: u32,
    pub dot: u32,
    pub frame_count: u64,
    /// Deterministic open bus value: the last byte on the bus.
    pub open_bus: u8,

    /// CPU-cycle budget accumulator for the PPU clock.
    /// WRAM data port address ($2181-$2183).
    pub wram_addr: u32,
    /// Fractional accumulator for the APU clock ratio.
    pub apu_pending: u64,
    /// The visible line currently being rendered (V-1), or -1 outside the
    /// visible area. Columns `[0, line_x)` of that line are already in the
    /// PPU frame buffer; the rest are rendered when the line ends or when the
    /// CPU writes a PPU register mid-line.
    pub render_line: i32,
    pub line_x: usize,
    /// CPU cycles consumed so far in the current scanline.
    pub line_cycles: u32,

    /// CPU cycles the APU has not run yet. It catches up when the CPU touches
    /// a port and at the end of the frame, so this is 0 between frames and
    /// not part of the save state.
    apu_owed: u64,
    /// CPU cycles of the current instruction the APU has run already.
    apu_ahead: u32,
    /// Bus accesses that may change state or read something that can change
    /// between scanline events. An idle loop makes none (see `skip_loop`).
    effects: u32,
    /// Where each 8 KiB page of the 24-bit bus reads from: a [`PAGE_WRAM`] or
    /// [`PAGE_ROM`] tag and an offset, or [`PAGE_SLOW`].
    pages: Box<[u32; 2048]>,
    /// The SA-1 chip, in the cartridges that have one.
    sa1: Option<Box<Sa1>>,
    /// The SuperFX and CX4 chips, likewise. A cartridge has one at most.
    superfx: Option<Box<SuperFx>>,
    cx4: Option<Box<Cx4>>,
    /// The CPU cycles that chip is behind, and whether it runs.
    chip_owed: u32,
    chip_runs: bool,
    /// The SuperFX has the ROM: `other_pages` are in use.
    superfx_has_rom: bool,
    other_pages: Box<[u32; 2048]>,
    /// The DSP-1 and S-DD1 chips, likewise.
    dsp1: Option<Box<Dsp1>>,
    sdd1: Option<Box<Sdd1>>,
    /// A chip holds the CPU's IRQ line.
    chip_irq: bool,
    /// Cheats on RAM, written before every frame.
    cheats: Vec<Code>,
    /// Where cheats changed the ROM, and what was there.
    patched: Vec<(usize, u8)>,
    /// Step through waits one instruction at a time, to test the short cuts.
    #[cfg(test)]
    no_skips: bool,
}

/// Page needs the full decode: registers, SRAM, unmapped space.
const PAGE_SLOW: u32 = 0;
const PAGE_WRAM: u32 = 1 << 30;
const PAGE_ROM: u32 = 2 << 30;
const PAGE_OFFSET: u32 = PAGE_WRAM - 1;

/// Build the read page table. It only short-cuts [`Machine::map_read`]: pages
/// that are not plainly WRAM or ROM stay on the slow path.
fn build_pages(cart: &Cartridge) -> Box<[u32; 2048]> {
    let mut pages = Box::new([PAGE_SLOW; 2048]);
    for (i, page) in pages.iter_mut().enumerate() {
        let (bank, off) = (i >> 3, (i & 7) << 13);
        let system = bank & 0x40 == 0;
        *page = match (bank, off) {
            (0x7E | 0x7F, _) => PAGE_WRAM | ((bank & 1) << 16 | off) as u32,
            (_, 0) if system => PAGE_WRAM,
            (_, 0x2000..=0x7FFF) if system => PAGE_SLOW,
            _ if cart.sram_offset((bank << 16 | off) as u32).is_some() => PAGE_SLOW,
            _ if cart.dsp1_status((bank << 16 | off) as u32).is_some() => PAGE_SLOW,
            _ => match cart.rom_page((bank << 16 | off) as u32) {
                Some(at) => PAGE_ROM | at as u32,
                None => PAGE_SLOW,
            },
        };
    }
    pages
}

/// A backward branch the CPU took, kept to recognise a loop that only waits.
struct LoopMark {
    cpu: Cpu,
    line_cycles: u32,
    line: u32,
    in_hblank: bool,
    effects: u32,
}

/// How many CPU cycles the SuperFX or CX4 may be behind.
const CHIP_BATCH: u32 = 32;

/// First CPU cycle of HBlank in a scanline: dot 256 of 341 (170.4 cycles).
const HBLANK_CYCLE: u32 = 171;

#[derive(Clone, Copy, Debug, Default)]
pub struct DmaChannel {
    pub dmap: u8,
    pub bbad: u8,
    /// General DMA: current source address. HDMA: table start (A1T).
    pub a1t: u16,
    /// Source address bank (A1B).
    pub a1b: u8,
    /// General DMA: byte counter (DAS). HDMA indirect: current data address.
    pub das: u16,
    /// HDMA indirect: data bank (DASB).
    pub dasb: u8,
    /// HDMA: current table pointer.
    pub a2a: u16,
    /// HDMA: line counter and repeat flag (NTRL).
    pub ntrl: u8,
    pub hdma_finished: bool,
    /// HDMA: move a unit on the next line. Set up again every frame, so it
    /// is not part of the save state.
    pub hdma_transfer: bool,
}

impl Machine {
    pub fn new(cart: Cartridge) -> Self {
        let mut wram = vec![0u8; 0x20000];
        // Power-on state is mostly undefined; zero is fine.
        wram[..].fill(0);
        let mut cpu = Cpu::new();
        let mut ppu = Ppu::new();
        ppu.reset();
        cpu.reset();
        let pages = build_pages(&cart);
        let sa1 = (cart.mapping == Mapping::Sa1).then(Box::default);
        let dsp1 = cart.dsp1.then(Box::default);
        let superfx = (cart.mapping == Mapping::SuperFx).then(Box::default);
        let cx4 = cart.cx4.then(Box::default);
        let sdd1 = (cart.mapping == Mapping::Sdd1).then(Box::default);
        // The view without ROM, for when the SuperFX has it.
        let mut other_pages = pages.clone();
        for page in other_pages.iter_mut().filter(|p| **p & !PAGE_OFFSET == PAGE_ROM) {
            *page = PAGE_SLOW;
        }
        Machine {
            cpu,
            ppu,
            cart,
            wram,
            apu: Apu::new(),
            nmitimen: 0,
            htime: 0,
            vtime: 0,
            nmi_flag: false,
            nmi_flag_read: false,
            irq_flag: false,
            nmi_request: false,
            in_vblank: false,
            in_hblank: false,
            joypad_read: false,
            joy1: 0,
            joy2: 0,
            joy_index: [0; 2],
            joy_strobe: false,
            auto_joy: false,
            wrmpya: 0xFF,
            wrdiv: 0xFFFF,
            rddiv: 0,
            rdmpy: 0,
            dma: [DmaChannel::default(); 8],
            hdma_enable: 0,
            dma_active: false,
            cycles_this_frame: 0,
            scanline: 0,
            dot: 0,
            frame_count: 0,
            open_bus: 0,
            wram_addr: 0,
            apu_pending: 0,
            render_line: -1,
            line_x: 0,
            line_cycles: 0,
            apu_owed: 0,
            apu_ahead: 0,
            effects: 0,
            pages,
            sa1,
            superfx,
            cx4,
            chip_owed: 0,
            chip_runs: false,
            superfx_has_rom: false,
            other_pages,
            dsp1,
            sdd1,
            chip_irq: false,
            cheats: Vec::new(),
            patched: Vec::new(),
            #[cfg(test)]
            no_skips: false,
        }
    }

    /// Use these cheats and no others. One on ROM changes the ROM until the
    /// next call; one on RAM is written before every frame, so that the game
    /// cannot change it for long. They are not part of a save state.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        for (at, old) in self.patched.drain(..).rev() {
            self.cart.rom[at] = old;
        }
        self.cheats.clear();
        for &code in codes {
            if self.cheat_ram(code.addr).is_some() {
                self.cheats.push(code);
            } else if let Some(at) = self.cart.rom_offset(code.addr) {
                self.patched.push((at, self.cart.rom[at]));
                self.cart.rom[at] = code.value;
            }
        }
    }

    /// The byte of work or save RAM behind `addr`.
    fn cheat_ram(&mut self, addr: u32) -> Option<&mut u8> {
        let (bank, off) = (addr >> 16 & 0xFF, addr & 0xFFFF);
        if let 0x7E | 0x7F = bank {
            return self.wram.get_mut((addr & 0x1_FFFF) as usize);
        }
        if bank & 0x40 == 0 && off < 0x2000 {
            return self.wram.get_mut(off as usize);
        }
        if let Some(sa1) = &mut self.sa1 {
            if bank & 0x40 == 0 && matches!(off, 0x3000..=0x37FF) {
                return Some(sa1.iram_byte(off as usize));
            }
            if bank & 0xF0 == 0x40 && !self.cart.sram.is_empty() {
                let at = (addr & 0xF_FFFF) as usize % self.cart.sram.len();
                return self.cart.sram.get_mut(at);
            }
        }
        let at = self.cart.sram_offset(addr)?;
        self.cart.sram.get_mut(at)
    }

    /// Power up and reset: the CPU fetches its reset vector through this bus.
    pub fn reset(&mut self) {
        self.nmitimen = 0;
        self.htime = 0;
        self.vtime = 0;
        self.nmi_flag = false;
        self.irq_flag = false;
        self.in_vblank = false;
        self.in_hblank = false;
        self.scanline = 0;
        self.dot = 0;
        self.cycles_this_frame = 0;
        self.line_cycles = 0;
        self.nmi_request = false;
        self.hdma_enable = 0;
        self.auto_joy = false;
        self.joypad_read = false;
        self.apu.reset();
        self.apu_owed = 0;
        self.apu_ahead = 0;
        self.ppu.reset();
        self.cpu.reset();
        if let Some(dsp1) = &mut self.dsp1 {
            **dsp1 = Dsp1::default();
        }
        if let Some(superfx) = &mut self.superfx {
            **superfx = SuperFx::default();
        }
        if let Some(cx4) = &mut self.cx4 {
            **cx4 = Cx4::default();
        }
        self.chip_owed = 0;
        self.sync_chip();
        if let Some(sdd1) = &mut self.sdd1 {
            **sdd1 = Sdd1::default();
            self.cart.set_rom_blocks(sdd1::BLOCKS);
            self.pages = build_pages(&self.cart);
        }
        if let Some(sa1) = &mut self.sa1 {
            sa1.reset(&mut self.cart);
            self.refresh_sa1();
        }
        // The reset sequence itself reads the vector through the bus, which
        // counts a few CPU cycles against the current frame.
        let mut cpu = std::mem::take(&mut self.cpu);
        let mut probe = ResetBus { machine: self, cycles: 0 };
        cpu.reset_sequence(&mut probe);
        let used = probe.cycles;
        self.cpu = cpu;
        self.cycles_this_frame += used;
    }

    // ------------------------------------------------------------------
    // Bus decode
    // ------------------------------------------------------------------

    /// Catch up with changes in the SA-1 that the hot paths keep copies of:
    /// the ROM it shows and the IRQ line.
    fn refresh_sa1(&mut self) {
        self.pages = build_pages(&self.cart);
        self.sync_sa1();
    }

    fn sync_sa1(&mut self) {
        if let Some(sa1) = &self.sa1 {
            self.chip_irq = sa1.snes_irq();
            // The chip can replace the vectors at the top of bank 0.
            let own = !sa1.replaces_vectors();
            if own != (self.pages[7] != PAGE_SLOW) {
                let rom = self.cart.rom_page(0xE000).filter(|_| own);
                self.pages[7] = rom.map_or(PAGE_SLOW, |at| PAGE_ROM | at as u32);
            }
        }
    }

    /// Run the SA-1 for `cycles` CPU cycles, or only until it raises an IRQ;
    /// returns the cycles it ran.
    fn run_sa1(&mut self, cycles: u32, until_irq: bool) -> u32 {
        let Some(sa1) = &mut self.sa1 else { return cycles };
        let ran = sa1.run(&mut self.cart, cycles, until_irq);
        self.sync_sa1();
        ran
    }

    /// Catch up with changes in the SuperFX or CX4 that the hot paths keep
    /// copies of: whether it runs and has the ROM, and the IRQ line.
    fn sync_chip(&mut self) {
        if let Some(cx4) = &self.cx4 {
            self.chip_irq = cx4.irq();
            self.chip_runs = cx4.running();
        }
        if let Some(superfx) = &self.superfx {
            self.chip_irq = superfx.irq();
            self.chip_runs = superfx.running();
            if superfx.has_rom() != self.superfx_has_rom {
                self.superfx_has_rom = !self.superfx_has_rom;
                std::mem::swap(&mut self.pages, &mut self.other_pages);
            }
        }
    }

    /// Run the SuperFX or CX4 for `cycles` CPU cycles more, or only until it stops;
    /// returns the cycles it ran. Few cycles are saved up, to save switching:
    /// the CPU sees the chip only in its registers, ROM and RAM, which catch
    /// up first, and in its IRQ.
    fn run_chip(&mut self, cycles: u32, now: bool) -> u32 {
        let owed = self.chip_owed;
        self.chip_owed += cycles;
        if !now && self.chip_owed < CHIP_BATCH {
            return cycles;
        }
        let due = std::mem::take(&mut self.chip_owed);
        if !self.chip_runs {
            return cycles;
        }
        let ran = match (&mut self.superfx, &mut self.cx4) {
            (Some(superfx), _) => superfx.run(&mut self.cart, due),
            (_, Some(cx4)) => cx4.run(&mut self.cart, due),
            _ => return cycles,
        };
        self.sync_chip();
        ran.saturating_sub(owed)
    }

    /// A read a cartridge chip answers: its registers and RAM.
    fn chip_read(&mut self, addr: u32) -> Option<u8> {
        if let Some(dsp1) = &mut self.dsp1 {
            return self.cart.dsp1_status(addr).map(|s| if s { dsp1.status() } else { dsp1.read() });
        }
        if self.superfx.is_some() {
            self.run_chip(0, true);
            let superfx = self.superfx.as_mut()?;
            let value = superfx.snes_read(addr, self.open_bus);
            // Reading the status takes the IRQ back.
            self.chip_irq = superfx.irq();
            return value;
        }
        if self.cx4.is_some() {
            self.run_chip(0, true);
            return self.cx4.as_ref()?.snes_read(addr);
        }
        if let Some(sdd1) = &self.sdd1 {
            return sdd1.read(&self.cart, addr);
        }
        self.sa1.as_mut()?.snes_read(&self.cart, addr, self.open_bus)
    }

    /// Offer a write to a cartridge chip; true when it took it.
    fn chip_write(&mut self, addr: u32, value: u8) -> bool {
        if let Some(dsp1) = &mut self.dsp1 {
            let status = self.cart.dsp1_status(addr);
            if status == Some(false) {
                dsp1.write(value);
            }
            return status.is_some();
        }
        if self.superfx.is_some() && self.cart.superfx_sees(addr) {
            self.run_chip(0, true);
            let taken = self.superfx.as_mut().is_some_and(|s| s.snes_write(&mut self.cart, addr, value));
            if taken {
                self.sync_chip();
            }
            return taken;
        }
        if self.cx4.is_some() {
            self.run_chip(0, true);
            let taken = self.cx4.as_mut().is_some_and(|c| c.snes_write(addr, value));
            self.sync_chip();
            return taken;
        }
        if let Some(sdd1) = &mut self.sdd1 {
            let blocks = self.cart.rom_blocks();
            let taken = sdd1.write(&mut self.cart, addr, value);
            if self.cart.rom_blocks() != blocks {
                self.pages = build_pages(&self.cart);
            }
            return taken;
        }
        let Some(sa1) = &mut self.sa1 else { return false };
        let taken = sa1.snes_write(&mut self.cart, addr, value);
        if taken && matches!(addr & 0xFFFF, 0x2220..=0x2223) && addr & 0x40_0000 == 0 {
            self.refresh_sa1();
        }
        taken
    }

    #[inline(always)]
    fn map_read(&mut self, addr: u32) -> u8 {
        let page = self.pages[(addr >> 13) as usize & 0x7FF];
        let at = ((page & PAGE_OFFSET) + (addr & 0x1FFF)) as usize;
        let v = match page & !PAGE_OFFSET {
            PAGE_WRAM => self.wram[at],
            PAGE_ROM => self.cart.rom[at],
            _ => return self.map_read_slow(addr),
        };
        self.open_bus = v;
        v
    }

    #[cold]
    #[inline(never)]
    fn map_read_slow(&mut self, addr: u32) -> u8 {
        let bank = (addr >> 16) as u8;
        let off = (addr & 0xFFFF) as u16;
        // Reading the interrupt flags while they are clear, or the blanking
        // status, gives the same answer until the next scanline event.
        let steady = bank & 0x40 == 0
            && match off {
                0x4210 => !self.nmi_flag,
                0x4211 => !self.irq_flag,
                0x4212 => true,
                _ => false,
            };
        if !steady {
            self.effects = self.effects.wrapping_add(1);
        }
        if let Some(v) = self.chip_read(addr) {
            self.open_bus = v;
            return v;
        }
        let v = match bank {
            // Low banks: system area, PPU, APU, internals, DMA.
            0x00..=0x3F | 0x80..=0xBF => match off {
                0x0000..=0x1FFF => self.wram[off as usize & 0x1FFF],
                0x2100..=0x213F => self.ppu_read(off),
                0x2140..=0x2143 => self.apu_read(off),
                0x2180 => self.wram_port_read(),
                0x4000..=0x42FF => self.internal_read(off),
                0x4300..=0x437F => self.dma_read(off & 0x7F),
                0x6000..=0x7FFF => self.cart.read_sram(addr),
                _ => self.cart.read_rom(addr),
            },
            // LoROM save RAM sits in the lower half of banks 70-7D and F0-FF.
            // Full-speed WRAM (banks 7E/7F).
            0x7E | 0x7F => {
                let i = (((bank as u32 & 1) << 16) | off as u32) as usize & 0x1FFFF;
                self.wram[i]
            }
            _ => self.cart.read(addr),
        };
        self.open_bus = v;
        v
    }

    fn map_write(&mut self, addr: u32, value: u8) {
        self.effects = self.effects.wrapping_add(1);
        self.open_bus = value;
        if self.chip_write(addr, value) {
            return;
        }
        let bank = (addr >> 16) as u8;
        let off = (addr & 0xFFFF) as u16;
        match bank {
            0x00..=0x3F | 0x80..=0xBF => match off {
                0x0000..=0x1FFF => self.wram[off as usize & 0x1FFF] = value,
                0x2100..=0x213F => self.ppu_write(off, value),
                0x2140..=0x2143 => self.apu_write(off, value),
                0x2180..=0x2183 => self.wram_port_write(off as u8, value),
                0x4016 => {
                    self.joy_strobe = value & 1 != 0;
                    if self.joy_strobe {
                        self.joy_index = [0; 2];
                    }
                }
                0x4200..=0x42FF => self.internal_write(off, value),
                0x4300..=0x437F => self.dma_write(off & 0x7F, value),
                0x6000..=0x7FFF => self.cart.write_sram(addr, value),
                _ => {}
            },
            0x7E | 0x7F => {
                let i = (((bank as u32 & 1) << 16) | off as u32) as usize & 0x1FFFF;
                self.wram[i] = value;
            }
            _ => self.cart.write_sram(addr, value),
        }
    }

    /// $2140-$2143: reads return the SPC700's output ports, writes go to its
    /// input ports.
    fn apu_read(&mut self, off: u16) -> u8 {
        self.sync_apu_to_now();
        let i = (off - 0x2140) as usize;
        self.apu.apu_to_cpu[i]
    }

    fn apu_write(&mut self, off: u16, value: u8) {
        self.sync_apu_to_now();
        let i = (off - 0x2140) as usize;
        self.apu.cpu_to_apu[i] = value;
    }

    /// Run the APU up to this very cycle of the current CPU instruction, which
    /// the frame loop has not counted yet.
    fn sync_apu_to_now(&mut self) {
        let counted = self.scanline * CYCLES_PER_LINE + self.line_cycles + self.apu_ahead;
        let more = self.cycles_this_frame.saturating_sub(counted);
        self.apu_ahead += more;
        self.apu_owed += more as u64;
        self.sync_apu();
    }

    /// Run the APU up to the end of the last finished CPU instruction. The
    /// two only meet at the four ports, so it need not run in between.
    fn sync_apu(&mut self) {
        self.apu_pending += std::mem::take(&mut self.apu_owed) * APU_CLOCK.0;
        let spc = self.apu_pending / APU_CLOCK.1;
        self.apu_pending %= APU_CLOCK.1;
        if spc > 0 {
            self.apu.run_cycles(spc);
        }
    }

    /// PPU registers at $2100-$213F. Write-only ports return open bus.
    fn ppu_read(&mut self, off: u16) -> u8 {
        match off {
            0x2134..=0x213F => {
                self.ppu.hcounter = (self.line_cycles * DOTS_PER_LINE / CYCLES_PER_LINE) as u16;
                self.ppu.read_reg(off)
            }
            _ => self.open_bus,
        }
    }

    /// Flush the already-rendered part of the active line up to column
    /// `col`, using the register state as it is now.
    fn flush_line_to(&mut self, col: usize) {
        if self.render_line < 0 {
            return;
        }
        let col = col.min(crate::ppu::HIRES_W);
        if col > self.line_x {
            self.ppu
                .render_columns(self.render_line as usize, self.line_x, col);
            self.line_x = col;
        }
    }

    fn ppu_write(&mut self, off: u16, value: u8) {
        // A register write mid-scanline takes effect from the current pixel
        // on: finish the columns already behind the beam with the old state.
        // The picture takes the 256 dots before HBlank, not the whole line.
        let dot = (self.line_cycles * DOTS_PER_LINE / CYCLES_PER_LINE) as usize;
        let col = dot.min(SCREEN_W) * self.ppu.display_width() / SCREEN_W;
        self.flush_line_to(col);
        self.ppu.write_reg(off, value);
    }

    fn internal_read(&mut self, off: u16) -> u8 {
        match off {
            0x4210 => {
                // RDNMI: NMI flag + CPU version (2). Here and below, the bits
                // nothing drives keep the last value on the bus.
                // Scanlines advance between instructions, but one that is
                // reading when VBlank starts sees it. A game that waits here
                // with NMI on depends on that: its handler clears the flag.
                let vblank = self.ppu.first_blank_line() as u32;
                let early = self.scanline < vblank && self.cycles_this_frame > vblank * CYCLES_PER_LINE;
                self.nmi_flag_read |= early;
                let v = (if self.nmi_flag || early { 0x80 } else { 0 }) | 0x02 | self.open_bus & 0x70;
                self.nmi_flag = false;
                v
            }
            0x4211 => {
                // TIMEUP: IRQ flag, cleared on read
                let v = (if self.irq_flag { 0x80 } else { 0 }) | self.open_bus & 0x7F;
                self.irq_flag = false;
                v
            }
            0x4212 => {
                // HVBJOY: vblank, hblank, joypad busy
                let mut v = self.open_bus & 0x3E;
                if self.in_vblank {
                    v |= 0x80;
                }
                if self.in_hblank {
                    v |= 0x40;
                }
                if self.joypad_read {
                    v |= 0x01;
                }
                v
            }
            0x4214 => self.rddiv as u8,
            0x4215 => (self.rddiv >> 8) as u8,
            0x4216 => self.rdmpy as u8,
            0x4217 => (self.rdmpy >> 8) as u8,
            // Automatic joypad read: the serial bits, first one (B) highest.
            0x4218 => self.joy1.reverse_bits() as u8,
            0x4219 => (self.joy1.reverse_bits() >> 8) as u8,
            0x421A => self.joy2.reverse_bits() as u8,
            0x421B => (self.joy2.reverse_bits() >> 8) as u8,
            0x421C..=0x421F => 0, // no multitap
            0x4016 => self.joy_serial(0),
            0x4017 => self.joy_serial(1),
            _ => self.open_bus,
        }
    }

    fn internal_write(&mut self, off: u16, value: u8) {
        match off {
            0x4200 => {
                let was = self.nmitimen;
                self.nmitimen = value;
                self.auto_joy = value & 1 != 0;
                if value & 0x30 == 0 {
                    self.irq_flag = false;
                }
                // Enabling NMI while the VBlank flag is still up fires one.
                if value & !was & 0x80 != 0 && self.nmi_flag {
                    self.nmi_request = true;
                }
            }
            0x4201 => {
                // WRIO: latch the H/V counters on the high-to-low transition
                if self.ppu.ophct == 0 && self.ppu.opvct == 0 {
                    // no-op placeholder; latches are rare outside light guns
                }
            }
            // Multiply and divide. The hardware takes 8 and 16 cycles; here
            // the result is ready at once, which correct code cannot notice.
            0x4202 => self.wrmpya = value,
            0x4203 => {
                self.rdmpy = self.wrmpya as u16 * value as u16;
                self.rddiv = value as u16;
            }
            0x4204 => self.wrdiv = (self.wrdiv & 0xFF00) | value as u16,
            0x4205 => self.wrdiv = (self.wrdiv & 0x00FF) | ((value as u16) << 8),
            0x4206 => {
                // Dividing by zero gives $FFFF and leaves the dividend.
                let divisor = value as u16;
                self.rddiv = self.wrdiv.checked_div(divisor).unwrap_or(0xFFFF);
                self.rdmpy = self.wrdiv.checked_rem(divisor).unwrap_or(self.wrdiv);
            }
            0x4207 => self.htime = (self.htime & 0xFF00) | value as u16,
            0x4208 => self.htime = (self.htime & 0x00FF) | ((value as u16 & 1) << 8),
            0x4209 => self.vtime = (self.vtime & 0xFF00) | value as u16,
            0x420A => self.vtime = (self.vtime & 0x00FF) | ((value as u16 & 1) << 8),
            0x420B => self.start_dma(value),
            0x420C => self.hdma_enable = value,
            0x420D => {}
            _ => {}
        }
    }

    fn dma_read(&mut self, off: u16) -> u8 {
        let ch = (off / 0x10) as usize;
        let reg = off % 0x10;
        let d = &self.dma[ch];
        match reg {
            0x0 => d.dmap,
            0x1 => d.bbad,
            0x2 => d.a1t as u8,
            0x3 => (d.a1t >> 8) as u8,
            0x4 => d.a1b,
            0x5 => d.das as u8,
            0x6 => (d.das >> 8) as u8,
            0x7 => d.dasb,
            0x8 => d.a2a as u8,
            0x9 => (d.a2a >> 8) as u8,
            0xA => d.ntrl,
            _ => 0,
        }
    }

    fn dma_write(&mut self, off: u16, value: u8) {
        let ch = (off / 0x10) as usize;
        let reg = off % 0x10;
        let d = &mut self.dma[ch];
        match reg {
            0x0 => d.dmap = value,
            0x1 => d.bbad = value,
            0x2 => d.a1t = (d.a1t & 0xFF00) | value as u16,
            0x3 => d.a1t = (d.a1t & 0x00FF) | ((value as u16) << 8),
            0x4 => d.a1b = value,
            0x5 => d.das = (d.das & 0xFF00) | value as u16,
            0x6 => d.das = (d.das & 0x00FF) | ((value as u16) << 8),
            0x7 => d.dasb = value,
            0x8 => d.a2a = (d.a2a & 0xFF00) | value as u16,
            0x9 => d.a2a = (d.a2a & 0x00FF) | ((value as u16) << 8),
            0xA => d.ntrl = value,
            _ => {}
        }
    }

    /// A-bus read for DMA: WRAM, ROM/SRAM. B-bus writes go to $21xx.
    fn dma_aread(&mut self, addr: u32) -> u8 {
        if let Some(v) = self.chip_read(addr) {
            return v;
        }
        let bank = (addr >> 16) as u8;
        let off = (addr & 0xFFFF) as u16;
        match bank {
            0x00..=0x3F | 0x80..=0xBF if off < 0x2000 => self.wram[off as usize & 0x1FFF],
            0x7E | 0x7F => self.wram[((bank as usize & 1) << 16 | off as usize) & 0x1FFFF],
            _ => self.cart.read(addr),
        }
    }

    fn dma_awrite(&mut self, addr: u32, value: u8) {
        if self.chip_write(addr, value) {
            return;
        }
        let bank = (addr >> 16) as u8;
        let off = (addr & 0xFFFF) as u16;
        match bank {
            0x7E | 0x7F => {
                self.wram[((bank as usize & 1) << 16 | off as usize) & 0x1FFFF] = value;
            }
            0x00..=0x3F | 0x80..=0xBF if off < 0x2000 => {
                self.wram[off as usize & 0x1FFF] = value;
            }
            _ => self.cart.write_sram(addr, value),
        }
    }

    /// The B-bus registers one transfer unit walks through, as offsets from
    /// BBAD, by DMAP bits 2-0. General DMA repeats the unit until its byte
    /// count runs out; HDMA moves one unit per line.
    fn dma_unit(dmap: u8) -> &'static [u8] {
        match dmap & 7 {
            0 => &[0],
            1 => &[0, 1],
            2 | 6 => &[0, 0],
            3 | 7 => &[0, 0, 1, 1],
            4 => &[0, 1, 2, 3],
            _ => &[0, 1, 0, 1],
        }
    }

    /// B-bus read ($2100 + reg) by DMA.
    fn dma_bread(&mut self, reg: u8) -> u8 {
        match reg {
            0x40..=0x43 => self.apu_read(0x2100 | reg as u16),
            0x80 => self.wram_port_read(),
            _ => self.ppu.read_reg(0x2100 | reg as u16),
        }
    }

    /// B-bus write ($2100 + reg) by DMA: the PPU, the APU ports or the WRAM
    /// port.
    fn dma_bwrite(&mut self, reg: u8, value: u8) {
        match reg {
            0x40..=0x43 => self.apu_write(0x2100 | reg as u16, value),
            0x80..=0x83 => self.wram_port_write(reg, value),
            _ => self.ppu.write_reg(0x2100 | reg as u16, value),
        }
    }

    /// Move one byte between A-bus address `a` and B-bus register `reg`, in
    /// the direction DMAP bit 7 gives.
    fn dma_byte(&mut self, dmap: u8, a: u32, reg: u8) {
        if dmap & 0x80 == 0 {
            let v = self.dma_aread(a);
            self.dma_bwrite(reg, v);
        } else {
            let v = self.dma_bread(reg);
            self.dma_awrite(a, v);
        }
    }

    /// $2180: read WRAM at the port address and step it.
    fn wram_port_read(&mut self) -> u8 {
        let v = self.wram[(self.wram_addr & 0x1FFFF) as usize];
        self.wram_addr = self.wram_addr.wrapping_add(1);
        v
    }

    /// $2180-$2183: write WRAM at the port address, or set the address.
    fn wram_port_write(&mut self, reg: u8, value: u8) {
        let v = value as u32;
        match reg {
            0x80 => {
                self.wram[(self.wram_addr & 0x1FFFF) as usize] = value;
                self.wram_addr = self.wram_addr.wrapping_add(1);
            }
            0x81 => self.wram_addr = (self.wram_addr & 0x1FF00) | v,
            0x82 => self.wram_addr = (self.wram_addr & 0x100FF) | (v << 8),
            _ => self.wram_addr = (self.wram_addr & 0x0FFFF) | ((v & 1) << 16),
        }
    }

    /// General DMA: transfer `das` bytes per channel on a write to $420B
    /// (0 means 65,536).
    fn start_dma(&mut self, mask: u8) {
        for ch in 0..8 {
            if mask & (1 << ch) == 0 {
                continue;
            }
            let d = self.dma[ch];
            // The base register itself never moves, only the unit's offsets.
            let unit = Self::dma_unit(d.dmap);
            let step: u16 = match (d.dmap >> 3) & 3 {
                0 => 1,
                2 => 0xFFFF, // -1
                _ => 0,
            };
            let count = if d.das == 0 { 0x10000 } else { d.das as u32 };
            let bank = (d.a1b as u32) << 16;
            // The source address wraps inside its bank.
            let mut src = d.a1t;
            // The S-DD1 can put unpacked data in place of what is there.
            let to_ppu = d.dmap & 0x80 == 0;
            let sdd1 = self.sdd1.as_mut().filter(|_| to_ppu);
            let mut unpacker = sdd1.and_then(|s| s.start(&self.cart, ch, bank | src as u32));
            for (_, offset) in (0..count).zip(unit.iter().cycle()) {
                let reg = d.bbad.wrapping_add(*offset);
                if let Some(unpacker) = &mut unpacker {
                    let v = unpacker.next(&self.cart);
                    self.dma_bwrite(reg, v);
                } else {
                    self.dma_byte(d.dmap, bank | src as u32, reg);
                }
                src = src.wrapping_add(step);
            }
            // 8 master clocks per byte, 6 per CPU cycle.
            self.cycles_this_frame += (count * 8).div_ceil(6);
            self.dma[ch].a1t = src;
            self.dma[ch].das = 0;
        }
    }

    /// HDMA setup at the top of the frame: every enabled channel starts over
    /// at its table. A channel enabled later in the frame waits for the next.
    fn hdma_init(&mut self) {
        for ch in 0..8 {
            let d = &mut self.dma[ch];
            // A channel that is off now can be switched on mid-frame. It then
            // goes on from what its registers hold ($43n8-$43nA).
            d.hdma_finished = false;
            d.hdma_transfer = self.hdma_enable != 0;
            if self.hdma_enable & (1 << ch) != 0 {
                d.a2a = d.a1t;
                self.hdma_load_entry(ch);
            }
        }
    }

    /// The next byte of a channel's HDMA table.
    fn hdma_table_byte(&mut self, ch: usize) -> u8 {
        let d = &mut self.dma[ch];
        let addr = (d.a1b as u32) << 16 | d.a2a as u32;
        d.a2a = d.a2a.wrapping_add(1);
        self.dma_aread(addr)
    }

    /// Read the next HDMA table entry: the line counter ($00 ends the table)
    /// and, in indirect mode, the address of its data.
    fn hdma_load_entry(&mut self, ch: usize) {
        let counter = self.hdma_table_byte(ch);
        self.dma[ch].ntrl = counter;
        self.dma[ch].hdma_finished = counter == 0;
        self.dma[ch].hdma_transfer = counter != 0;
        if counter != 0 && self.dma[ch].dmap & 0x40 != 0 {
            let lo = self.hdma_table_byte(ch);
            let hi = self.hdma_table_byte(ch);
            self.dma[ch].das = u16::from_le_bytes([lo, hi]);
        }
    }

    /// HDMA for the scanline about to be drawn. An entry moves one unit on
    /// its first line; with bit 7 of the counter set (repeat) it moves a new
    /// unit on every line. The data follows the counter in the table, or in
    /// indirect mode sits at DASB:DAS.
    fn hdma_line(&mut self) {
        for ch in 0..8 {
            if self.hdma_enable & (1 << ch) == 0 || self.dma[ch].hdma_finished {
                continue;
            }
            if self.dma[ch].hdma_transfer {
                let dmap = self.dma[ch].dmap;
                for offset in Self::dma_unit(dmap) {
                    let d = &mut self.dma[ch];
                    let (bank, at) = if dmap & 0x40 != 0 {
                        (d.dasb, &mut d.das)
                    } else {
                        (d.a1b, &mut d.a2a)
                    };
                    let addr = (bank as u32) << 16 | *at as u32;
                    *at = at.wrapping_add(1);
                    let reg = d.bbad.wrapping_add(*offset);
                    self.dma_byte(dmap, addr, reg);
                }
            }
            let d = &mut self.dma[ch];
            d.ntrl = d.ntrl.wrapping_sub(1);
            d.hdma_transfer = d.ntrl & 0x80 != 0;
            if d.ntrl & 0x7F == 0 {
                self.hdma_load_entry(ch);
            }
        }
    }

    // ------------------------------------------------------------------
    // Per-scanline PPU clock and interrupts
    // ------------------------------------------------------------------

    fn advance_scanline(&mut self, cpu: &mut Cpu) {
        let line = self.scanline;
        // Visible lines 1..224 (239 in overscan mode) in V counter
        // coordinates: scanline index 0 is V=0 (post-vblank / pre-render),
        // line 1 is V=1.
        let v = line as u16;
        self.ppu.vcounter = v;
        let vblank = self.ppu.first_blank_line();
        self.in_vblank = (vblank..=261).contains(&v);
        // The automatic joypad read keeps the ports busy for three lines.
        // Games wait for it to start as well as to end.
        self.joypad_read = self.auto_joy && (vblank..vblank + 3).contains(&v);
        if v == vblank && self.auto_joy && !self.joy_strobe {
            // It takes all 16 bits from the ports. Games read one more to see
            // if there is a controller: then it is 1.
            self.joy_index = [16; 2];
        }
        if v >= 1 && v < vblank {
            self.hdma_line();
            self.ppu.begin_line(v as usize - 1);
            // Start the line; columns are rendered as the clock advances so
            // mid-scanline register writes land on the right pixels.
            self.render_line = (v - 1) as i32;
            self.line_x = 0;
        } else {
            self.render_line = -1;
            self.line_x = SCREEN_W;
        }
        if v == vblank {
            self.ppu.begin_vblank();
            // Start of VBlank: set the flag and fire NMI if enabled.
            self.nmi_flag = !std::mem::take(&mut self.nmi_flag_read);
            self.ppu.nmi_flag = true;
            if self.nmitimen & 0x80 != 0 {
                cpu.trigger_nmi();
            }
        }
        if v == 0 {
            // End of VBlank: clear NMI flag.
            self.nmi_flag = false;
            self.ppu.nmi_flag = false;
            self.hdma_init();
            self.ppu.begin_frame();
        }
    }

    /// The cycle of the current line at which the H/V timer raises its IRQ:
    /// every line at HTIME, line VTIME at its start, or line VTIME at HTIME,
    /// by $4200 bits 5-4.
    #[inline(always)]
    fn irq_cycle(&self) -> Option<u32> {
        let mode = (self.nmitimen >> 4) & 3;
        if mode == 0 || (mode & 2 != 0 && self.ppu.vcounter != self.vtime) {
            return None;
        }
        let dot = if mode & 1 != 0 { self.htime as u32 } else { 0 };
        (dot < DOTS_PER_LINE).then(|| dot * CYCLES_PER_LINE / DOTS_PER_LINE)
    }

    /// Raise the timer IRQ if its cycle is in `[from, to]`.
    #[inline(always)]
    fn check_timer(&mut self, cpu: &mut Cpu, from: u32, to: u32) {
        if self.irq_cycle().is_some_and(|at| from <= at && at <= to) {
            self.irq_flag = true;
            cpu.set_irq(true);
        }
    }

    /// True when a test asked for single stepping (see `no_skips`).
    #[inline(always)]
    fn stepping(&self) -> bool {
        #[cfg(test)]
        return self.no_skips;
        #[cfg(not(test))]
        false
    }

    /// Pass on what the last instruction did to the interrupt registers. The
    /// CPU is lent out while it runs, so the bus cannot reach it directly.
    #[inline(always)]
    fn sync_interrupts(&mut self, cpu: &mut Cpu) {
        let irq = self.irq_flag | self.chip_irq;
        if cpu.irq_line != irq {
            cpu.set_irq(irq);
        }
        if self.nmi_request {
            self.nmi_request = false;
            cpu.trigger_nmi();
        }
    }

    /// Fast-forward a loop that only waits, such as polling $4212 or a WRAM
    /// flag until an interrupt handler changes it. Called after a short
    /// backward jump that took `used` cycles; returns the cycles to skip.
    ///
    /// If the CPU is back in exactly the state it had at the previous jump,
    /// with no side effects and no scanline event in between, then every
    /// further round is identical until the next event (the H/V timer, HBlank
    /// or the end of the line). Skip as many whole rounds as end before it.
    /// `timed` is the first cycle the timer has not looked at.
    fn skip_loop(
        &mut self,
        cpu: &Cpu,
        mark: &mut Option<LoopMark>,
        line: u32,
        used: u32,
        timed: u32,
    ) -> u32 {
        let now = self.line_cycles + used;
        let in_hblank = now >= HBLANK_CYCLE;
        let event = if in_hblank { CYCLES_PER_LINE } else { HBLANK_CYCLE };
        let event = self.irq_cycle().filter(|&at| at >= timed).map_or(event, |at| at.min(event));
        if let Some(m) = mark
            && m.effects == self.effects
            && m.line == line
            && m.in_hblank == in_hblank
            && m.cpu == *cpu
            && now < event
        {
            let round = now - m.line_cycles;
            let skip = (event - 1 - now) / round * round;
            self.cycles_this_frame += skip;
            m.line_cycles = now + skip;
            return skip;
        }
        *mark = Some(LoopMark {
            cpu: cpu.clone(),
            line_cycles: now,
            line,
            in_hblank,
            effects: self.effects,
        });
        0
    }

    /// Run until the next frame is complete. Returns the frame in RGB.
    pub fn run_frame(&mut self) {
        // An instruction or a DMA can end well inside the next frame. That
        // time is part of it: dropped, the sound would run ahead of the game.
        self.cycles_this_frame = self.line_cycles;
        self.scanline = 0;
        self.dot = 0;
        for i in 0..self.cheats.len() {
            let Code { addr, value } = self.cheats[i];
            if let Some(byte) = self.cheat_ram(addr) {
                *byte = value;
            }
        }

        // The CPU runs in bursts; after each burst we advance the scanline
        // clock by the cycles consumed. A scanline is 227 CPU cycles.
        let mut cur_line = 0u32;

        // The CPU borrows the rest of the machine as its bus, so it lives
        // outside for the whole frame.
        let mut cpu = std::mem::take(&mut self.cpu);
        self.sync_interrupts(&mut cpu);
        let mut mark: Option<LoopMark> = None;
        // The SA-1 can end a wait at any time, so its games take no short cut
        // through loops, and sleep only until it raises an IRQ. So does a
        // SuperFX or CX4, but only while it runs.
        let alone = self.sa1.is_none();
        if let Some(sa1) = &mut self.sa1 {
            sa1.new_frame();
        }
        // The first cycle of this line the H/V timer has not looked at.
        let mut timed = 0;
        'frame: while cur_line < LINES_PER_FRAME {
            let used = if self.line_cycles >= CYCLES_PER_LINE {
                0 // The last frame's DMA took this line and maybe more.
            } else if cpu.halted() && !self.stepping() {
                // Nothing happens before the next scanline event: sleep
                // through the whole wait instead of one cycle at a time.
                cpu.in_interrupt = false;
                let timer = self.irq_cycle().filter(|&at| at >= timed);
                let n = timer.unwrap_or(CYCLES_PER_LINE) - self.line_cycles;
                let n = if self.chip_runs {
                    self.run_chip(n, true).max(1)
                } else {
                    self.run_sa1(n, true)
                };
                self.cycles_this_frame += n;
                n
            } else {
                let (pc, pbr) = (cpu.pc, cpu.pbr);
                let before = self.cycles_this_frame;
                cpu.step(self);
                self.sync_interrupts(&mut cpu);
                let used = self.cycles_this_frame - before;
                if !alone {
                    self.run_sa1(used, false);
                } else if self.chip_runs {
                    self.run_chip(used, false);
                }
                // A short jump backwards may be a loop that only waits.
                if pc.wrapping_sub(cpu.pc) < 32 && pbr == cpu.pbr && alone && !self.chip_runs && !self.stepping() {
                    used + self.skip_loop(&cpu, &mut mark, cur_line, used, timed)
                } else {
                    used
                }
            };
            if !alone || self.superfx.is_some() || self.cx4.is_some() {
                self.sync_interrupts(&mut cpu);
            }
            self.apu_owed += (used - std::mem::take(&mut self.apu_ahead)) as u64;
            self.line_cycles += used;
            // Columns are rendered lazily: the whole line at its end, or in
            // pieces when a PPU register write lands mid-line (see ppu_write).
            // That keeps lines with no mid-line writes on the fast path.
            self.in_hblank = self.line_cycles >= HBLANK_CYCLE;
            // Also count any DMA cycles added inside step (they bump the
            // shared counter directly).
            while self.line_cycles >= CYCLES_PER_LINE {
                self.check_timer(&mut cpu, timed, CYCLES_PER_LINE - 1);
                timed = 0;
                self.line_cycles -= CYCLES_PER_LINE;
                let w = self.ppu.display_width();
                self.flush_line_to(w);
                self.advance_scanline(&mut cpu);
                cur_line += 1;
                self.scanline = cur_line;
                if cur_line >= LINES_PER_FRAME {
                    break 'frame;
                }
            }
            self.check_timer(&mut cpu, timed, self.line_cycles);
            timed = self.line_cycles + 1;
        }
        self.cpu = cpu;
        self.sync_apu();
        self.apu.sync_dsp();
        self.render_line = -1;
        self.line_x = 0;
        self.frame_count += 1;

        // Flush the PPU output into the frame buffer.
        // The PPU writes straight into its own `frame` as lines are rendered.
    }

    /// Active display width: 512 in hi-res modes 5/6 (and pseudo-hires),
    /// 256 otherwise.
    pub fn frame_width(&self) -> usize {
        self.ppu.frame_width()
    }

    /// Lines of the picture: 448 when the game interlaces it, 224 otherwise.
    pub fn frame_height(&self) -> usize {
        self.ppu.frame_height()
    }

    /// The composite frame (0x00RRGGBB) packed at the active width, row-major.
    pub fn frame_packed(&self) -> Vec<u32> {
        let w = self.frame_width();
        let mut out = Vec::with_capacity(w * self.frame_height());
        for y in 0..self.frame_height() {
            let row = &self.ppu.frame[y * crate::ppu::HIRES_W..y * crate::ppu::HIRES_W + w];
            out.extend_from_slice(row);
        }
        out
    }

    /// The raw PPU frame buffer: `frame_height` rows, 512 apart.
    pub fn frame(&self) -> &[u32] {
        &self.ppu.frame[..self.frame_height() * crate::ppu::HIRES_W]
    }

    pub fn frame_rgb(&self) -> Vec<u8> {
        let w = self.frame_width();
        let mut out = Vec::with_capacity(w * self.frame_height() * 3);
        for y in 0..self.frame_height() {
            for &p in &self.ppu.frame[y * crate::ppu::HIRES_W..y * crate::ppu::HIRES_W + w] {
                out.push((p >> 16) as u8);
                out.push((p >> 8) as u8);
                out.push(p as u8);
            }
        }
        out
    }
}

/// Bit masks for joypad input (SNES controller).
#[derive(Clone, Copy, Debug, Default)]
pub struct Button(pub u16);

impl Button {
    pub const B: u16 = 1 << 0;
    pub const Y: u16 = 1 << 1;
    pub const SELECT: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const UP: u16 = 1 << 4;
    pub const DOWN: u16 = 1 << 5;
    pub const LEFT: u16 = 1 << 6;
    pub const RIGHT: u16 = 1 << 7;
    pub const A: u16 = 1 << 8;
    pub const X: u16 = 1 << 9;
    pub const L: u16 = 1 << 10;
    pub const R: u16 = 1 << 11;
}

/// Auto joypad read: called at the end of each frame, sampling the latched
/// controller state into $4218-$421F. With no input device, everything is
/// released; a caller (the CLI or window frontend) can set `joy1`/`joy2`.
impl Machine {
    /// Read the next button of a controller port: B, Y, Select, Start, Up,
    /// Down, Left, Right, A, X, L, R, four zeros, then ones.
    fn joy_serial(&mut self, port: usize) -> u8 {
        let buttons = [self.joy1, self.joy2][port];
        let index = self.joy_index[port];
        if !self.joy_strobe {
            self.joy_index[port] = (index + 1).min(16);
        }
        if index < 16 { (buttons >> index) as u8 & 1 } else { 1 }
    }

    pub fn set_joypad(&mut self, p1: u16, p2: u16) {
        self.joy1 = p1;
        self.joy2 = p2;
    }

    /// Automatic joypad read at the end of VBlank (the real hardware samples
    /// the controller ports into $4218-$421F once per frame).
    pub fn auto_joypad(&mut self) {
        let _ = self.auto_joy;
    }
}

/// The CPU's bus, which charges cycles to the machine.
impl Bus for Machine {
    #[inline(always)]
    fn read(&mut self, addr: u32) -> u8 {
        self.cycles_this_frame += 1;
        self.map_read(addr)
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.cycles_this_frame += 1;
        self.map_write(addr, value);
    }

    fn idle(&mut self) {
        self.cycles_this_frame += 1;
    }
}

/// A local adapter used only during reset, so the reset vector fetch does not
/// re-borrow the whole machine.
struct ResetBus<'a> {
    machine: &'a mut Machine,
    cycles: u32,
}

impl Bus for ResetBus<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        self.cycles += 1;
        self.machine.map_read(addr)
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.cycles += 1;
        self.machine.map_write(addr, value);
    }
    fn idle(&mut self) {
        self.cycles += 1;
    }
}


// --- save states ---------------------------------------------------------

/// Magic for the save-state format (versioned by the trailing number).
pub const STATE_MAGIC: &[u8; 9] = b"EZSNESST4";
/// The previous formats, still loaded. Version 3 lacks what `Ppu::save_v4`
/// writes, version 2 also what `Ppu::save_v3`
/// writes; version 1 also ends before the multiplier and
/// divider registers and the second controller port's state.
/// A state without the picture (see [`Machine::snapshot_into`]).
const SNAPSHOT_MAGIC: &[u8; 9] = b"EZSNESNAP";
const STATE_MAGIC_V3: &[u8; 9] = b"EZSNESST3";
const STATE_MAGIC_V2: &[u8; 9] = b"EZSNESST2";
const STATE_MAGIC_V1: &[u8; 9] = b"EZSNESST1";

impl Machine {
    /// Serialize the whole machine. The cartridge ROM itself is not included:
    /// the state is tied to a ROM by its 64-bit ROM id (FNV-1a) and a load
    /// into a different ROM is refused.
    pub fn save(&self) -> Vec<u8> {
        self.save_into(Vec::new())
    }

    /// [`Machine::save`] into a buffer whose contents are discarded, so a
    /// caller that saves every frame can recycle the allocation.
    pub fn save_into(&self, buffer: Vec<u8>) -> Vec<u8> {
        self.write_state(buffer, STATE_MAGIC, true)
    }

    /// The state without the picture, for [`crate::rewind`]: smaller, and
    /// only for loading back in the same session. Loading one leaves the
    /// picture as it is.
    pub fn snapshot_into(&self, buffer: Vec<u8>) -> Vec<u8> {
        self.write_state(buffer, SNAPSHOT_MAGIC, false)
    }

    fn write_state(&self, mut buffer: Vec<u8>, magic: &[u8; 9], picture: bool) -> Vec<u8> {
        buffer.clear();
        // Frame, VRAM, WRAM, APU RAM and SRAM, plus room for the registers.
        buffer.reserve(
            self.ppu.frame.len() * 4
                + self.ppu.vram.len() * 2
                + self.wram.len()
                + self.apu.ram.len()
                + self.cart.sram.len()
                + 0x1000,
        );
        let mut w = crate::state::Writer { bytes: buffer };
        w.bytes(magic);
        w.u64(self.cart.rom_id);
        self.cpu.save(&mut w);
        self.ppu.save(&mut w, picture);
        self.apu.save(&mut w);
        w.bytes(&self.wram);
        // Machine control state.
        w.u8(self.nmitimen);
        w.u16(self.htime);
        w.u16(self.vtime);
        w.bool(self.nmi_flag);
        w.bool(self.irq_flag);
        w.bool(self.in_vblank);
        w.bool(self.in_hblank);
        w.bool(self.joypad_read);
        w.u16(self.joy1);
        w.u16(self.joy2);
        w.u8(self.joy_index[0]);
        w.bool(self.auto_joy);
        for d in &self.dma {
            w.u8(d.dmap);
            w.u8(d.bbad);
            w.u16(d.a1t);
            w.u8(d.a1b);
            w.u16(d.das);
            w.u8(d.dasb);
            w.u16(d.a2a);
            w.u8(d.ntrl);
            w.bool(d.hdma_finished);
        }
        w.u8(self.hdma_enable);
        w.u32(self.cycles_this_frame);
        w.u32(self.scanline);
        w.u32(self.dot);
        w.u64(self.frame_count);
        w.u8(self.open_bus);
        w.u32(self.wram_addr);
        w.u64(self.apu_pending);
        w.u32(self.render_line as u32);
        w.u32(self.line_x as u32);
        w.u32(self.line_cycles);
        // Battery-backed SRAM.
        w.u32(self.cart.sram.len() as u32);
        w.bytes(&self.cart.sram);
        // Since version 2.
        w.u8(self.wrmpya);
        w.u16(self.wrdiv);
        w.u16(self.rddiv);
        w.u16(self.rdmpy);
        w.u8(self.joy_index[1]);
        w.bool(self.joy_strobe);
        self.ppu.save_v3(&mut w);
        self.ppu.save_v4(&mut w, picture);
        if let Some(dsp1) = &self.dsp1 {
            dsp1.save(&mut w);
        }
        if let Some(superfx) = &self.superfx {
            superfx.save(&mut w);
            w.u32(self.chip_owed);
        }
        if let Some(cx4) = &self.cx4 {
            cx4.save(&mut w);
            w.u32(self.chip_owed);
        }
        if let Some(sdd1) = &self.sdd1 {
            sdd1.save(&self.cart, &mut w);
        }
        if let Some(sa1) = &self.sa1 {
            sa1.save(&mut w);
        }
        w.bytes
    }

    /// Restore a state produced by [`Machine::save`].
    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = crate::state::Reader::new(data);
        let magic = r.bytes(9)?;
        let v1 = magic == STATE_MAGIC_V1;
        let picture = magic != SNAPSHOT_MAGIC;
        let v4 = magic == STATE_MAGIC || !picture;
        let v3 = v4 || magic == STATE_MAGIC_V3;
        if !v3 && !v1 && magic != STATE_MAGIC_V2 {
            return Err("not an ezsnes save state for this version (bad magic)".into());
        }
        let rom_id = r.u64()?;
        if rom_id != self.cart.rom_id {
            return Err("state belongs to a different ROM".into());
        }
        self.cpu.load(&mut r)?;
        self.ppu.load(&mut r, picture)?;
        self.apu.load(&mut r)?;
        let wram_len = self.wram.len();
        self.wram.copy_from_slice(r.bytes(wram_len)?);
        self.nmitimen = r.u8()?;
        self.htime = r.u16()?;
        self.vtime = r.u16()?;
        self.nmi_flag = r.bool()?;
        self.irq_flag = r.bool()?;
        self.in_vblank = r.bool()?;
        self.in_hblank = r.bool()?;
        self.joypad_read = r.bool()?;
        self.joy1 = r.u16()?;
        self.joy2 = r.u16()?;
        self.joy_index[0] = r.u8()?;
        self.auto_joy = r.bool()?;
        for d in self.dma.iter_mut() {
            d.dmap = r.u8()?;
            d.bbad = r.u8()?;
            d.a1t = r.u16()?;
            d.a1b = r.u8()?;
            d.das = r.u16()?;
            d.dasb = r.u8()?;
            d.a2a = r.u16()?;
            d.ntrl = r.u8()?;
            d.hdma_finished = r.bool()?;
        }
        self.hdma_enable = r.u8()?;
        self.cycles_this_frame = r.u32()?;
        self.scanline = r.u32()?;
        self.dot = r.u32()?;
        self.frame_count = r.u64()?;
        self.open_bus = r.u8()?;
        self.wram_addr = r.u32()?;
        self.apu_pending = r.u64()?;
        self.render_line = r.u32()? as i32;
        self.line_x = r.u32()? as usize;
        self.line_cycles = r.u32()?;
        let sram_len = r.u32()? as usize;
        let sram = r.bytes(sram_len)?;
        if sram.len() == self.cart.sram.len() {
            self.cart.sram.copy_from_slice(sram);
        }
        (self.wrmpya, self.wrdiv, self.rddiv, self.rdmpy) =
            if v1 { (0xFF, 0xFFFF, 0, 0) } else { (r.u8()?, r.u16()?, r.u16()?, r.u16()?) };
        (self.joy_index[1], self.joy_strobe) =
            if v1 { (self.joy_index[0], false) } else { (r.u8()?, r.bool()?) };
        if v3 {
            self.ppu.load_v3(&mut r, picture)?;
        }
        if v4 {
            self.ppu.load_v4(&mut r, picture)?;
        }
        if let Some(dsp1) = &mut self.dsp1 {
            dsp1.load(&mut r)?;
        }
        if let Some(superfx) = &mut self.superfx {
            superfx.load(&mut r)?;
            self.chip_owed = r.u32()?.min(CHIP_BATCH);
            self.sync_chip();
        }
        if let Some(cx4) = &mut self.cx4 {
            cx4.load(&mut r)?;
            self.chip_owed = r.u32()?.min(CHIP_BATCH);
            self.sync_chip();
        }
        if let Some(sdd1) = &mut self.sdd1 {
            sdd1.load(&mut r, &mut self.cart)?;
            self.pages = build_pages(&self.cart);
        }
        if let Some(sa1) = &mut self.sa1 {
            sa1.load(&mut r, &mut self.cart)?;
            self.refresh_sa1();
        }
        r.finish()
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn test_machine(rom: Vec<u8>) -> Machine {
        let cart = Cartridge::from_image(&rom).unwrap();
        Machine::new(cart)
    }

    #[test]
    fn wram_mirrors() {
        let rom = vec![0u8; 0x8000];
        let mut m = test_machine(rom);
        m.map_write(0x000100, 0x12);
        assert_eq!(m.map_read(0x000100), 0x12);
        assert_eq!(m.map_read(0x7E0100), 0x12);
    }

    #[test]
    fn ppu_register_write_reaches_ppu() {
        let rom = vec![0u8; 0x8000];
        let mut m = test_machine(rom);
        m.map_write(0x002100, 0x0F);
        assert_eq!(m.ppu.inidisp, 0x0F);
    }

    /// The read page table is only a short cut: it must agree with the full
    /// decode everywhere, whatever the ROM size.
    #[test]
    fn page_table_matches_the_full_decode() {
        for len in [0x8000, 0x20000, 0x18000, 0x9234, 0x300000] {
            let rom = (0..len).map(|i: usize| (i ^ (i >> 7) ^ (i >> 15)) as u8).collect();
            let mut m = test_machine(rom);
            for (i, b) in m.wram.iter_mut().enumerate() {
                *b = (i ^ (i >> 5) ^ (i >> 13)) as u8;
            }
            for page in 0..2048u32 {
                if m.pages[page as usize] == PAGE_SLOW {
                    continue;
                }
                for off in (0..0x2000).step_by(0x3F).chain([0x1FFF]) {
                    let addr = page << 13 | off;
                    assert_eq!(m.map_read(addr), m.map_read_slow(addr), "{len:#x} {addr:#08x}");
                }
            }
        }
    }

    /// A program that spins on $4212 and then on a WRAM flag, or sleeps in
    /// WAI, ends every frame in the same state as one stepped without the
    /// loop and halt short cuts.
    #[test]
    fn skipped_waits_match_single_stepping() {
        // CLC XCE; wait: LDA $4212 / BPL; INC $20; LDA $4212 / BMI; back.
        let poll: &[u8] = &[
            0x18, 0xFB, 0xAD, 0x12, 0x42, 0x10, 0xFB, 0xE6, 0x20, 0xAD, 0x12, 0x42, 0x30, 0xFB,
            0x80, 0xF2,
        ];
        let wai: &[u8] = &[0x18, 0xFB, 0xE6, 0x20, 0xCB];
        let spin: &[u8] = &[0xA5, 0x20, 0xF0, 0xFC];
        // SEP #$20; IRQ at V=100 and NMI on; CLI; wait for $20 or sleep.
        let irq_on = [
            0x18, 0xFB, 0xE2, 0x20, 0xA9, 0x64, 0x8D, 0x09, 0x42, 0xA9, 0xA0, 0x8D, 0x00, 0x42,
            0x58,
        ];
        // The same with an H-IRQ at H=$64 on every line, and with H=$64, V=$64.
        let timer = |mode: u8, tail: &[u8]| {
            let mut code = irq_on.to_vec();
            code[10] = mode;
            code.splice(6..6, [0x8D, 0x07, 0x42]);
            [&code[..], tail].concat()
        };
        let h_spin = timer(0x90, &[0xA5, 0x21, 0xC5, 0x21, 0xF0, 0xFA]);
        let h_wai = timer(0x90, &[0xCB, 0x80, 0xFD]);
        let hv_spin = timer(0xB0, &[0xA5, 0x21, 0xC5, 0x21, 0xF0, 0xFA]);
        let irq_spin = [&irq_on[..], &[0xA5, 0x20, 0xC5, 0x20, 0xF0, 0xFA]].concat();
        let irq_wai = [&irq_on[..], &[0xCB, 0x80, 0xFD]].concat();
        // SEI; WAI; LDA $4211, with the V-IRQ.
        let masked = [&irq_on[..14], &[0x78, 0xCB, 0xE6, 0x22, 0xAD, 0x11, 0x42, 0x80, 0xF8]].concat();
        for code in [poll, wai, spin, &masked, &irq_spin, &irq_wai, &h_spin, &h_wai, &hv_spin] {
            let mut rom = vec![0u8; 0x8000];
            rom[..code.len()].copy_from_slice(code);
            // IRQ and NMI handler: LDA $4211; INC $20; RTI.
            rom[0x1000..0x1006].copy_from_slice(&[0xAD, 0x11, 0x42, 0xE6, 0x20, 0x40]);
            for vector in [0x7FEA, 0x7FEE] {
                rom[vector..vector + 2].copy_from_slice(&0x9000u16.to_le_bytes());
            }
            rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
            let (mut fast, mut slow) = (test_machine(rom.clone()), test_machine(rom));
            slow.no_skips = true;
            fast.reset();
            slow.reset();
            for frame in 0..5 {
                fast.run_frame();
                slow.run_frame();
                assert!(fast.save() == slow.save(), "frame {frame} differs, code {code:02x?}");
            }
        }
    }

    fn write_all(m: &mut Machine, writes: &[(u32, u8)]) {
        for &(addr, value) in writes {
            m.map_write(addr, value);
        }
    }

    /// Run a native-mode program (8-bit A) whose NMI handler counts in $20
    /// and whose IRQ handler reads $4211 and counts in $21.
    fn run_program(code: &[u8], frames: u32) -> Machine {
        let mut rom = vec![0u8; 0x8000];
        rom[..4].copy_from_slice(&[0x18, 0xFB, 0xE2, 0x20]);
        rom[4..4 + code.len()].copy_from_slice(code);
        rom[0x1000..0x1003].copy_from_slice(&[0xE6, 0x20, 0x40]);
        rom[0x1100..0x1106].copy_from_slice(&[0xAD, 0x11, 0x42, 0xE6, 0x21, 0x40]);
        rom[0x7FEA..0x7FEC].copy_from_slice(&0x9000u16.to_le_bytes());
        rom[0x7FEE..0x7FF0].copy_from_slice(&0x9100u16.to_le_bytes());
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        let mut m = test_machine(rom);
        m.reset();
        for _ in 0..frames {
            m.run_frame();
        }
        m
    }

    /// With the I flag set, an IRQ still ends WAI, but its handler does not
    /// run: the program goes on. SEI; WAI is a common way to wait for a line.
    #[test]
    fn a_masked_irq_ends_wai() {
        let m = run_program(&[
            0xA9, 0x64, 0x8D, 0x09, 0x42, // V = 100
            0xA9, 0x20, 0x8D, 0x00, 0x42, 0x78, // V-IRQ on; SEI
            0xCB, 0xE6, 0x22, 0xAD, 0x11, 0x42, 0x80, 0xF8, // WAI; INC $22; LDA $4211
        ], 5);
        assert_eq!(m.wram[0x22], 5, "woken once a frame");
        assert_eq!(m.wram[0x21], 0, "the handler never runs");
    }

    /// Reading $4211 in the handler ends the IRQ, so a V-IRQ comes once a
    /// frame and the main program keeps running.
    #[test]
    fn reading_timeup_releases_the_irq() {
        let m = run_program(&[
            0xA9, 0x64, 0x8D, 0x09, 0x42, // V = 100
            0xA9, 0x20, 0x8D, 0x00, 0x42, 0x58, // V-IRQ on; CLI
            0xE6, 0x22, 0x80, 0xFC, // count in $22 forever
        ], 5);
        assert_eq!(m.wram[0x21], 5, "one IRQ a frame");
        assert_ne!(m.wram[0x22], 0, "the main program runs");
    }

    /// The three timer modes: every line at H, once a frame at V, and once a
    /// frame at H on line V. Slept through and spun through.
    #[test]
    fn timer_irq_modes() {
        // (mode, HTIME, IRQs in a frame)
        for (mode, htime, want) in [(0x10, 100, 262), (0x20, 100, 1), (0x30, 100, 1), (0x10, 341, 0)] {
            for wait in [[0xCB, 0x80, 0xFD], [0xEA, 0x80, 0xFE]] {
                let [lo, hi] = u16::to_le_bytes(htime);
                let mut code = vec![
                    0xA9, lo, 0x8D, 0x07, 0x42, 0xA9, hi, 0x8D, 0x08, 0x42, // HTIME
                    0xA9, 0x64, 0x8D, 0x09, 0x42, // VTIME = 100
                    0xA9, mode, 0x8D, 0x00, 0x42, 0x58,
                ];
                code.extend(wait);
                let mut m = run_program(&code, 1);
                // Count over a whole frame, in 8 bits.
                m.wram[0x21] = 0;
                m.run_frame();
                assert_eq!(m.wram[0x21], want as u8, "mode {mode:02x}, H {htime}, {wait:02x?}");
            }
        }
    }

    /// An H-IRQ lands at its dot: a colour change in its handler splits every
    /// line near HTIME.
    #[test]
    fn h_irq_fires_at_its_dot() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        m.nmitimen = 0x10;
        for (htime, cycle) in [(0, Some(0)), (170, Some(113)), (340, Some(226)), (341, None)] {
            m.htime = htime;
            assert_eq!(m.irq_cycle(), cycle, "H {htime}");
        }
        m.nmitimen = 0x30;
        m.htime = 170;
        m.vtime = 50;
        assert_eq!(m.irq_cycle(), None, "another line");
        m.ppu.vcounter = 50;
        assert_eq!(m.irq_cycle(), Some(113));
    }

    /// The automatic read has B in the top bit, then Y, Select, Start, the
    /// D-pad (Up, Down, Left, Right), A, X, L and R.
    #[test]
    fn automatic_joypad_read_uses_the_hardware_layout() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        let layout = [
            (Button::B, 0x8000), (Button::Y, 0x4000), (Button::SELECT, 0x2000),
            (Button::START, 0x1000), (Button::UP, 0x0800), (Button::DOWN, 0x0400),
            (Button::LEFT, 0x0200), (Button::RIGHT, 0x0100), (Button::A, 0x0080),
            (Button::X, 0x0040), (Button::L, 0x0020), (Button::R, 0x0010),
        ];
        for (button, word) in layout {
            m.set_joypad(button, 0);
            assert_eq!([m.map_read(0x4218), m.map_read(0x4219)], u16::to_le_bytes(word));
            assert_eq!([m.map_read(0x421A), m.map_read(0x421B)], [0, 0]);
            m.set_joypad(0, button);
            assert_eq!([m.map_read(0x421A), m.map_read(0x421B)], u16::to_le_bytes(word));
        }
    }

    /// $4016/$4017: a strobe restarts both ports, each shifts on its own,
    /// and after 16 bits a controller sends ones.
    #[test]
    fn serial_joypad_read_restarts_on_strobe() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        m.set_joypad(Button::B | Button::RIGHT, Button::Y);
        for _ in 0..2 {
            write_all(&mut m, &[(0x4016, 1), (0x4016, 0)]);
            let read = |m: &mut Machine, addr| {
                (0..16).fold(0u16, |bits, i| bits | ((m.map_read(addr) & 1) as u16) << i)
            };
            assert_eq!(read(&mut m, 0x4016), Button::B | Button::RIGHT);
            assert_eq!(read(&mut m, 0x4017), Button::Y, "port 2 did not move");
            assert_eq!(m.map_read(0x4016) & 1, 1, "ones after the last button");
        }
    }

    /// A HiROM game starts at its reset vector and runs from banks $C0 up.
    #[test]
    fn hirom_program_runs() {
        let mut rom = vec![0u8; 0x20000];
        rom[0xFFC0..0xFFD5].copy_from_slice(b"HIROM PROGRAM        ");
        rom[0xFFD5] = 0x31;
        rom[0xFFFC..0xFFFE].copy_from_slice(&0x9000u16.to_le_bytes());
        // SEI; JML $C11234 / LDA $C12000; STA $20; STP
        rom[0x9000..0x9005].copy_from_slice(&[0x78, 0x5C, 0x34, 0x12, 0xC1]);
        rom[0x11234..0x1123B].copy_from_slice(&[0xAF, 0x00, 0x20, 0xC1, 0x85, 0x20, 0xDB]);
        rom[0x12000] = 0x5A;
        let mut m = test_machine(rom);
        m.reset();
        assert_eq!(m.cpu.pc, 0x9000);
        m.run_frame();
        assert_eq!(m.wram[0x20], 0x5A);
    }

    /// The game counts $10 down and copies a ROM byte to $11, $12 and $13.
    #[test]
    fn cheats_hold_ram_and_change_rom_until_they_are_off() {
        let mut rom = vec![0u8; 0x8000];
        // SEI; loop: DEC $10; LDA $9000; STA $11; BRA loop
        rom[..10].copy_from_slice(&[0x78, 0xC6, 0x10, 0xAD, 0x00, 0x90, 0x85, 0x11, 0x80, 0xF7]);
        rom[0x1000] = 0x22;
        rom[0x7FD8] = 3;
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        let mut m = test_machine(rom.clone());
        m.reset();
        m.run_frame();
        let plain = m.save();
        let code = |addr, value| Code { addr, value };
        m.set_cheats(&[
            code(0x7E0123, 0x63), code(0x000124, 0x64), code(0x7F0000, 0x65), code(0x700010, 0x66),
            // The same ROM byte twice, by two of its addresses.
            code(0x009000, 0x33), code(0x809000, 0x44),
        ]);
        assert_eq!(m.cart.rom_id, Cartridge::from_image(&rom).unwrap().rom_id, "saves still fit");
        m.wram[0x123] = 1;
        m.run_frame();
        assert_eq!((m.wram[0x123], m.wram[0x124], m.wram[0x1_0000], m.cart.sram[0x10]), (0x63, 0x64, 0x65, 0x66));
        assert_eq!(m.wram[0x11], 0x44);
        // What the game writes does not last beyond the frame.
        m.wram[0x123] = 1;
        m.run_frame();
        assert_eq!(m.wram[0x123], 0x63);
        // A state from before loads, and the cheats go on.
        m.load(&plain).unwrap();
        m.run_frame();
        assert_eq!((m.wram[0x123], m.wram[0x11]), (0x63, 0x44));
        m.set_cheats(&[]);
        assert_eq!(m.cart.rom, rom);
        m.wram[0x123] = 1;
        m.run_frame();
        assert_eq!((m.wram[0x123], m.wram[0x11]), (1, 0x22));
    }

    /// The SA-1's two memories are not where other cartridges have RAM.
    #[test]
    fn cheats_reach_the_memory_of_the_sa1() {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7FC0..0x7FD5].copy_from_slice(b"SA-1 TEST            ");
        rom[0x7FD5..0x7FD9].copy_from_slice(&[0x23, 0x35, 10, 5]);
        let mut m = test_machine(rom);
        m.set_cheats(&[Code { addr: 0x003010, value: 7 }, Code { addr: 0x400123, value: 8 }]);
        m.run_frame();
        assert_eq!((m.map_read(0x003010), m.cart.sram[0x123]), (7, 8));
    }

    /// LoROM save RAM at $70:0000 for the CPU and for DMA.
    #[test]
    fn lorom_save_ram_reads_back() {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7FD8] = 3; // 8 KiB
        let mut m = test_machine(rom);
        for addr in [0x700010, 0x7D1FFF, 0xF00123] {
            m.map_write(addr, 0x5A);
            assert_eq!(m.map_read(addr), 0x5A, "{addr:#08x}");
        }
        assert_eq!(m.cart.sram[0x10], 0x5A);
        // DMA $70:0010.. to WRAM $7E:2000.
        m.map_write(0x700011, 0xA5);
        write_all(&mut m, &[
            (0x2181, 0x00), (0x2182, 0x20), (0x2183, 0x00),
            (0x4300, 0x00), (0x4301, 0x80), (0x4302, 0x10), (0x4303, 0x00), (0x4304, 0x70),
            (0x4305, 2), (0x4306, 0), (0x420B, 0x01),
        ]);
        assert_eq!(m.wram[0x2000..0x2002], [0x5A, 0xA5]);
    }

    /// Enabling NMI while the VBlank flag is up fires one at once; writing
    /// the bit again while it is already on does not.
    #[test]
    fn enabling_nmi_during_vblank_fires_it_once() {
        let m = run_program(&[
            0xAD, 0x12, 0x42, 0x10, 0xFB, // wait for VBlank (leaves $4210 alone)
            0xA9, 0x80, 0x8D, 0x00, 0x42, 0x8D, 0x00, 0x42, // NMI on, twice
            0xEA, 0xCB, 0x80, 0xFD, // sleep
        ], 1);
        assert_eq!(m.wram[0x20], 1);
    }

    /// Draw one frame with HDMA channel 0 on and return the window
    /// positions ($2126-$2129) each visible line saw.
    fn hdma_windows(dmap: u8, table: &[u8], data: &[u8]) -> Vec<[u8; 4]> {
        let mut m = test_machine(vec![0u8; 0x8000]);
        m.wram[0x1000..0x1000 + table.len()].copy_from_slice(table);
        m.wram[0x1800..0x1800 + data.len()].copy_from_slice(data);
        write_all(&mut m, &[
            (0x4300, dmap), (0x4301, 0x26), (0x4302, 0), (0x4303, 0x10), (0x4304, 0x7E),
            (0x4307, 0x7E), (0x420C, 1),
        ]);
        m.hdma_init();
        (0..8)
            .map(|_| {
                m.hdma_line();
                m.ppu.wh
            })
            .collect()
    }

    /// A channel switched on in the middle of a frame starts from the table
    /// address and line counter the program put in its registers.
    #[test]
    fn hdma_can_start_mid_frame() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        m.wram[0x1000..0x1006].copy_from_slice(&[2, 7, 1, 9, 0, 0]);
        write_all(&mut m, &[
            (0x4300, 0), (0x4301, 0x26), (0x4302, 0), (0x4303, 0x10), (0x4304, 0x7E), (0x420C, 0),
        ]);
        m.hdma_init();
        let line = |m: &mut Machine| {
            m.hdma_line();
            m.ppu.wh[0]
        };
        assert_eq!(line(&mut m), 0);
        write_all(&mut m, &[(0x4308, 0), (0x4309, 0x10), (0x430A, 1), (0x420C, 1)]);
        // The counter runs out on this line, then the table takes over.
        assert_eq!([(); 5].map(|_| line(&mut m)), [0, 7, 7, 9, 9]);
        assert!(m.dma[0].hdma_finished);
    }

    #[test]
    fn hdma_follows_its_table() {
        // Repeat: a new unit on each of 3 lines, then one value held for 2
        // lines, then the end of the table.
        let lines = hdma_windows(1, &[0x83, 1, 2, 3, 4, 5, 6, 2, 7, 8, 0], &[]);
        let pairs: Vec<_> = lines.iter().map(|w| (w[0], w[1])).collect();
        assert_eq!(pairs, [(1, 2), (3, 4), (5, 6), (7, 8), (7, 8), (7, 8), (7, 8), (7, 8)]);

        // Indirect: the entry holds a pointer, the data is read from there.
        let lines = hdma_windows(0x40, &[0x82, 0x00, 0x18, 1, 0x02, 0x18, 0], &[11, 12, 13]);
        assert_eq!(lines.iter().map(|w| w[0]).collect::<Vec<_>>(), [11, 12, 13, 13, 13, 13, 13, 13]);
    }

    #[test]
    fn hdma_modes_use_their_register_pattern() {
        let cases = [
            (0, [1, 0, 0, 0]), (1, [1, 2, 0, 0]), (2, [2, 0, 0, 0]), (3, [2, 4, 0, 0]),
            (4, [1, 2, 3, 4]), (5, [3, 4, 0, 0]), (6, [2, 0, 0, 0]), (7, [2, 4, 0, 0]),
        ];
        for (mode, want) in cases {
            assert_eq!(hdma_windows(mode, &[1, 1, 2, 3, 4, 0], &[])[0], want, "mode {mode}");
        }
    }

    /// A channel enabled during VBlank, as an NMI handler does, starts at
    /// its own table on the next frame.
    #[test]
    fn hdma_enabled_in_vblank_works_on_the_next_frame() {
        let mut m = run_program(&[
            0xAD, 0x12, 0x42, 0x10, 0xFB, // wait for VBlank
            0xA9, 0x01, 0x8D, 0x0C, 0x42, 0x80, 0xFE, // HDMA channel 0 on; stop
        ], 0);
        m.wram[0x1000..0x1003].copy_from_slice(&[1, 0x55, 0]);
        m.dma[0] = DmaChannel { bbad: 0x26, a1t: 0x1000, a1b: 0x7E, ..Default::default() };
        m.run_frame();
        assert_eq!(m.ppu.wh[0], 0, "not in the frame that enabled it");
        m.run_frame();
        assert_eq!(m.ppu.wh[0], 0x55);
    }

    /// DMA reaches WRAM through $2180 and the APU ports, not only the PPU.
    #[test]
    fn dma_reaches_the_wram_and_apu_ports() {
        let mut rom = vec![0u8; 0x8000];
        for i in 0..0x400 {
            rom[0x2000 + i] = (i ^ (i >> 3)) as u8 | 1;
        }
        let mut m = test_machine(rom.clone());
        write_all(&mut m, &[
            (0x2181, 0x00), (0x2182, 0x40), (0x2183, 0x01), // WRAM $14000
            (0x4300, 0x00), (0x4301, 0x80), (0x4302, 0x00), (0x4303, 0xA0), (0x4304, 0x00),
            (0x4305, 0x00), (0x4306, 0x04), (0x420B, 0x01),
        ]);
        assert_eq!(m.wram[0x14000..0x14400], rom[0x2000..0x2400]);
        assert_eq!(m.wram[0x14400], 0);
        write_all(&mut m, &[
            (0x4300, 0x04), (0x4301, 0x40), (0x4302, 0x00), (0x4303, 0xA0),
            (0x4305, 4), (0x4306, 0), (0x420B, 0x01),
        ]);
        assert_eq!(m.apu.cpu_to_apu, rom[0x2000..0x2004]);
    }

    /// NMI and IRQ, native and emulation mode: RTI resumes at exactly the
    /// instruction that was interrupted.
    #[test]
    fn interrupts_return_to_the_interrupted_instruction() {
        for native in [false, true] {
            for nmi in [false, true] {
                let mut rom = vec![0xEAu8; 0x8000]; // NOPs
                rom[0] = 0x58; // CLI
                rom[1..3].copy_from_slice(&[0x18, if native { 0xFB } else { 0xEA }]);
                rom[0x1000] = 0x40; // RTI
                for vector in [0x7FEA, 0x7FEE, 0x7FFA, 0x7FFE] {
                    rom[vector..vector + 2].copy_from_slice(&0x9000u16.to_le_bytes());
                }
                rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
                let mut m = test_machine(rom);
                m.reset();
                let mut cpu = std::mem::take(&mut m.cpu);
                for _ in 0..5 {
                    cpu.step(&mut m);
                }
                cpu.p |= 0x30; // 8-bit registers
                let (pc, s, p) = (cpu.pc, cpu.s, cpu.p);
                if nmi { cpu.trigger_nmi() } else { cpu.set_irq(true) }
                cpu.step(&mut m);
                assert_eq!(cpu.pc, 0x9000, "in the handler");
                cpu.set_irq(false);
                cpu.step(&mut m);
                assert_eq!((cpu.pc, cpu.s, cpu.p), (pc, s, p), "native {native}, nmi {nmi}");
            }
        }
    }

    /// 4 KiB from WRAM to VRAM through $2118/$2119: all of it arrives, in
    /// order, and costs 8 master clocks a byte.
    #[test]
    fn long_dma_fills_vram() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        for i in 0..0x1000 {
            m.wram[0x3000 + i] = (i ^ (i >> 8)) as u8;
        }
        write_all(&mut m, &[
            (0x2115, 0x80), (0x2116, 0x00), (0x2117, 0x20),
            (0x4300, 0x01), (0x4301, 0x18), (0x4302, 0x00), (0x4303, 0x30), (0x4304, 0x7E),
            (0x4305, 0x00), (0x4306, 0x10),
        ]);
        let before = m.cycles_this_frame;
        m.map_write(0x420B, 0x01);
        for i in 0..0x800 {
            let want = u16::from_le_bytes([m.wram[0x3000 + i * 2], m.wram[0x3001 + i * 2]]);
            assert_eq!(m.ppu.vram[0x2000 + i], want, "word {i:#x}");
        }
        assert_eq!(m.ppu.vram[0x2800], 0, "nothing past the end");
        assert_eq!(m.cycles_this_frame - before, (0x1000 * 8u32).div_ceil(6));
        assert_eq!((m.dma[0].a1t, m.dma[0].das, m.dma[0].bbad), (0x4000, 0, 0x18));
    }

    /// Each transfer mode walks its own register pattern. BG scroll registers
    /// show it: every one keeps the last byte written to it as its high bits.
    #[test]
    fn dma_modes_use_their_register_pattern() {
        // (mode, registers written by eight bytes 0..=7: last byte for each)
        let cases: [(u8, &[(u8, u8)]); 5] = [
            (0, &[(0, 7)]),
            (1, &[(0, 6), (1, 7)]),
            (2, &[(0, 7)]),
            (3, &[(0, 5), (1, 7)]),
            (4, &[(0, 4), (1, 5), (2, 6), (3, 7)]),
        ];
        for (mode, want) in cases {
            let mut m = test_machine(vec![0u8; 0x8000]);
            for (i, b) in m.wram[..8].iter_mut().enumerate() {
                *b = i as u8;
            }
            // $2126-$2129 (window positions) are plain one-byte registers.
            m.ppu.wh = [0xEE; 4];
            write_all(&mut m, &[
                (0x4310, mode), (0x4311, 0x26), (0x4312, 0), (0x4313, 0), (0x4314, 0x7E),
                (0x4315, 8), (0x4316, 0), (0x420B, 0x02),
            ]);
            let mut expect = [0xEE; 4];
            for &(reg, v) in want {
                expect[reg as usize] = v;
            }
            assert_eq!(m.ppu.wh, expect, "mode {mode}");
        }
    }

    /// A DMA longer than OAM must not run off the end: addresses past the
    /// high table mirror it.
    #[test]
    fn dma_past_the_end_of_oam_mirrors_the_high_table() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        for (i, b) in m.wram[..0x400].iter_mut().enumerate() {
            *b = (i >> 2) as u8;
        }
        write_all(&mut m, &[
            (0x4300, 0), (0x4301, 0x04), (0x4302, 0), (0x4303, 0), (0x4304, 0x7E),
            (0x4305, 0), (0x4306, 0x04), (0x420B, 0x01),
        ]);
        assert_eq!(m.ppu.oam[..512], m.wram[..512]);
        assert_eq!(m.ppu.oam[512..], m.wram[0x3E0..0x400], "the last mirror wins");
    }

    /// SETINI bit 2 moves VBlank, its NMI and the joypad read to line 240.
    #[test]
    fn overscan_starts_vblank_later() {
        for (setini, start) in [(0, 225), (4, 240)] {
            let mut m = test_machine(vec![0u8; 0x8000]);
            write_all(&mut m, &[(0x2133, setini), (0x4200, 1)]);
            let mut cpu = Cpu::default();
            for v in 0..LINES_PER_FRAME {
                m.scanline = v;
                m.advance_scanline(&mut cpu);
                assert_eq!(m.in_vblank, v >= start, "line {v}");
                assert_eq!(m.nmi_flag, v >= start, "line {v}");
                assert_eq!(m.joypad_read, (start..start + 3).contains(&v), "line {v}");
                assert_eq!(m.render_line, if (1..start).contains(&v) { v as i32 - 1 } else { -1 });
            }
        }
    }

    /// The machine counts the lines of mosaic blocks: of a pattern of lit and
    /// dark lines, blocks of two show only the lit ones.
    #[test]
    fn mosaic_blocks_are_counted_over_a_frame() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        (0..8).for_each(|row| m.ppu.vram[0x1000 + row] = if row % 2 == 1 { 0xFF } else { 0 });
        m.ppu.cgram[1] = 0x7FFF;
        write_all(&mut m, &[(0x2100, 15), (0x210B, 1), (0x212C, 1), (0x2106, 0x11)]);
        m.run_frame();
        assert!(m.frame_packed().iter().all(|&p| p == 0xFF_FF_FF));
    }

    /// An interlaced picture survives a save state, and the field flips once
    /// a frame. A state without a picture leaves the one on screen alone.
    #[test]
    fn interlaced_pictures_and_states() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        let field = |m: &mut Machine| m.map_read(0x213F) & 0x80;
        let first = field(&mut m);
        m.run_frame();
        assert_ne!(field(&mut m), first);
        let plain = m.snapshot_into(Vec::new());
        // Backdrop colours: a different one in each field.
        write_all(&mut m, &[(0x2100, 15), (0x2133, 1), (0x2106, 0x51)]);
        for colour in [31, 0x3E0] {
            m.ppu.cgram[0] = colour;
            m.run_frame();
        }
        assert_eq!((m.frame_width(), m.frame_height()), (512, 448));
        assert_eq!(m.frame().len(), 512 * 448);
        assert_eq!(m.frame_packed().len(), 512 * 448);
        assert_eq!(m.frame_rgb().len(), 512 * 448 * 3);
        assert_ne!(m.frame()[0], m.frame()[512]);
        let state = m.save();
        let mut other = test_machine(vec![0u8; 0x8000]);
        other.load(&state).unwrap();
        assert!(other.frame() == m.frame());
        assert!(other.save() == state);
        m.run_frame();
        other.run_frame();
        assert!(other.save() == m.save());

        let picture = m.frame().to_vec();
        m.load(&plain).unwrap();
        assert!(m.frame() == picture);
        assert_eq!((m.frame_width(), m.frame_height()), (512, 448));
        m.run_frame();
        assert_eq!((m.frame_width(), m.frame_height()), (256, 224));
    }

    /// Super Mario All-Stars takes a 0 here for "nothing in port 1" and
    /// listens to port 2 instead.
    #[test]
    fn the_automatic_joypad_read_empties_the_ports() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        m.run_frame();
        assert_eq!(m.map_read(0x4016) & 1, 0, "off: still at the first button");
        m.map_write(0x4200, 1);
        m.run_frame();
        assert_eq!([m.map_read(0x4016) & 1, m.map_read(0x4017) & 1], [1, 1]);
        // Reading by hand starts over.
        m.set_joypad(0b10, 0);
        write_all(&mut m, &[(0x4016, 1), (0x4016, 0)]);
        assert_eq!([(); 3].map(|_| m.map_read(0x4016) & 1), [0, 1, 0]);
    }

    #[test]
    fn hardware_multiply_and_divide() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        let result = |m: &mut Machine| {
            let mut word = |a| m.map_read(a) as u16 | (m.map_read(a + 1) as u16) << 8;
            (word(0x4214), word(0x4216))
        };
        write_all(&mut m, &[(0x4202, 200), (0x4203, 123)]);
        assert_eq!(result(&mut m).1, 200 * 123);
        write_all(&mut m, &[(0x4204, 0x39), (0x4205, 0x30), (0x4206, 100)]);
        assert_eq!(result(&mut m), (123, 45), "12345 / 100");
        m.map_write(0x4206, 0);
        assert_eq!(result(&mut m), (0xFFFF, 12345), "divide by zero");

        // The registers survive a save state; a version 1 state still loads.
        let state = m.save();
        let mut other = test_machine(vec![0u8; 0x8000]);
        other.load(&state).unwrap();
        assert_eq!(result(&mut other), (0xFFFF, 12345));
        let mut v3 = state[..state.len() - 3].to_vec();
        v3[..9].copy_from_slice(STATE_MAGIC_V3);
        other.load(&v3).unwrap();
        assert_eq!(result(&mut other), (0xFFFF, 12345));
        let mut v2 = state[..state.len() - 9].to_vec();
        v2[..9].copy_from_slice(STATE_MAGIC_V2);
        other.load(&v2).unwrap();
        assert_eq!(result(&mut other), (0xFFFF, 12345));
        let mut v1 = state[..state.len() - 18].to_vec();
        v1[..9].copy_from_slice(STATE_MAGIC_V1);
        other.load(&v1).unwrap();
        assert_eq!(result(&mut other), (0, 0));
    }

    #[test]
    fn rdnmi_clears_flag() {
        let rom = vec![0u8; 0x8000];
        let mut m = test_machine(rom);
        m.nmi_flag = true;
        let v = m.map_read(0x004210);
        assert_eq!(v & 0x80, 0x80);
        assert!(!m.nmi_flag);
        // LDA $4210: bits 4-6 are the last byte fetched, the address's $42.
        let m = run_program(&[0xAD, 0x10, 0x42, 0x85, 0x10, 0xCB], 1);
        assert_eq!(m.wram[0x10] & 0x7F, 0x42);
    }

    /// The automatic joypad read reports busy for a while in VBlank; games
    /// wait for it to start and then to end.
    #[test]
    fn automatic_joypad_read_is_busy_in_vblank() {
        let wait = [
            0xA9, 0x01, 0x8D, 0x00, 0x42, // automatic read on
            0xAD, 0x12, 0x42, 0x29, 0x01, 0xF0, 0xF9, // until busy
            0xAD, 0x12, 0x42, 0x29, 0x01, 0xD0, 0xF9, // until done
            0xAD, 0x12, 0x42, 0x85, 0x10, 0xE6, 0x11, 0xDB,
        ];
        let m = run_program(&wait, 2);
        assert_eq!(m.wram[0x11], 1, "both waits end");
        assert_eq!(m.wram[0x10] & 0x81, 0x80, "still in VBlank");
        let m = run_program(&[&[0xEA; 5], &wait[5..]].concat(), 2);
        assert_eq!(m.wram[0x11], 0, "never busy while it is off");
    }

    /// A game restarted mid-song uploads its sound driver again, which only
    /// works if the SPC700 is back in its boot ROM.
    #[test]
    fn reset_restarts_the_sound_chip() {
        let mut m = run_program(&[0xDB], 1);
        assert!(m.apu.ready());
        m.apu.control = 0;
        m.apu.spc.pc = 0x0200;
        m.apu.apu_to_cpu = [0; 4];
        m.hdma_enable = 0xFF;
        m.reset();
        m.run_frame();
        assert!(m.apu.ready());
        assert_eq!(m.hdma_enable, 0);
    }

    /// A register written in HBlank must leave the line before it alone.
    #[test]
    fn a_write_in_hblank_misses_the_line() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        for (cycle, column) in [(0, 0), (85, 127), (HBLANK_CYCLE, 256), (220, 256)] {
            m.render_line = 0;
            m.line_x = 0;
            m.line_cycles = cycle;
            m.map_write(0x2100, 0x0F);
            assert_eq!(m.line_x, column, "cycle {cycle}");
        }
    }

    /// An SA-1 cartridge: `main` runs on the console's CPU at $8000 and `chip`
    /// on the SA-1 at $C000, both in native mode with 8-bit A.
    fn sa1_machine(main: &[u8], chip: &[u8], extra: &[(usize, &[u8])]) -> Machine {
        let mut rom = vec![0u8; 0x10_0000];
        rom[0x7FC0..0x7FD5].copy_from_slice(b"SA-1 TEST            ");
        rom[0x7FD5..0x7FD9].copy_from_slice(&[0x23, 0x35, 10, 5]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        for (at, code) in [(0, main), (0x4000, chip)] {
            rom[at..at + 4].copy_from_slice(&[0x18, 0xFB, 0xE2, 0x20]);
            rom[at + 4..at + 4 + code.len()].copy_from_slice(code);
        }
        for (at, code) in extra {
            rom[*at..*at + code.len()].copy_from_slice(code);
        }
        let mut m = Machine::new(Cartridge::from_sfc(&rom).unwrap());
        m.reset();
        m
    }

    /// LDA #value; STA addr for each pair.
    fn stores(writes: &[(u16, u8)]) -> Vec<u8> {
        writes.iter().flat_map(|&(a, v)| [0xA9, v, 0x8D, a as u8, (a >> 8) as u8]).collect()
    }

    /// The two CPUs play ping-pong: the console asks with $2200, the chip
    /// counts in shared RAM from its IRQ handler and answers with an IRQ whose
    /// vector it supplies.
    fn ping_pong() -> Machine {
        let mut main = stores(&[
            (0x2203, 0x00), (0x2204, 0xC0), // chip starts at $C000
            (0x2207, 0x00), (0x2208, 0xD0), // its IRQs go to $D000
            (0x2229, 0xFF), (0x2201, 0x80), (0x2200, 0x00),
        ]);
        main.push(0x58); // CLI
        main.extend([0xA9, 0x00, 0x8D, 0x00, 0x20, 0xAD, 0x10, 0x30, 0xF0, 0xFB]); // wait for $3010
        main.extend(stores(&[(0x2200, 0x85)])); // ask, message 5
        main.extend([0xCB, 0xE6, 0x30, 0x80, 0xF6]); // sleep; count wakes in $30; ask again
        let mut chip = stores(&[
            (0x222A, 0xFF), (0x2227, 0x80), (0x220E, 0x00), (0x220F, 0x90), // console's IRQ: $9000
            (0x220A, 0x80), (0x3010, 0x01),
        ]);
        chip.extend([0x58, 0xA5, 0x40, 0xC5, 0x40, 0xF0, 0xFA]); // CLI; spin
        // Chip's IRQ: clear, count in $41, keep the message, answer.
        let mut chip_irq = stores(&[(0x220B, 0x80)]);
        chip_irq.extend([0xE6, 0x41, 0xAD, 0x01, 0x23, 0x85, 0x42]);
        chip_irq.extend(stores(&[(0x2209, 0xC3)]));
        chip_irq.push(0x40);
        // Console's IRQ: count in $50, keep $2300, clear.
        let mut main_irq = vec![0xE6, 0x50, 0xD0, 0x02, 0xE6, 0x51, 0xAD, 0x00, 0x23, 0x85, 0x52];
        main_irq.extend(stores(&[(0x2202, 0x80)]));
        main_irq.push(0x40);
        sa1_machine(&main, &chip, &[(0x5000, &chip_irq), (0x1000, &main_irq)])
    }

    #[test]
    fn the_sa1_and_the_cpu_interrupt_each_other() {
        let mut m = ping_pong();
        m.run_frame();
        let (asked, answered) = (m.chip_read(0x3041).unwrap(), m.wram[0x50]);
        let total = u16::from_le_bytes([m.wram[0x50], m.wram[0x51]]);
        assert!((500..5000).contains(&total), "{total} answers in a frame");
        assert!(asked.wrapping_sub(answered) <= 1, "{asked} asked, {answered} answered");
        assert_eq!(m.chip_read(0x3042).unwrap(), 0x05, "the message; the flag is cleared");
        assert_eq!(m.wram[0x52], 0xC3, "flag, vector switch and message");
        assert!(answered.wrapping_sub(m.wram[0x30]) <= 1, "each one ends a sleep");
    }

    /// A state saved between any two frames goes on exactly like the
    /// original, the chip and rewind included.
    #[test]
    fn sa1_states_continue_exactly() {
        let mut m = ping_pong();
        let mut rewind = crate::rewind::Rewind::new();
        for frame in 0..6 {
            let state = m.save();
            let mut copy = ping_pong();
            copy.load(&state).unwrap();
            rewind.record(&m, 0);
            m.run_frame();
            copy.run_frame();
            assert!(m.save() == copy.save(), "frame {frame}");
            m.apu.drain_samples();
        }
        let last = m.save();
        for _ in 0..3 {
            assert!(rewind.step_back(&mut m));
        }
        for _ in 0..3 {
            m.run_frame();
        }
        assert!(m.save()[..] == last[..], "replayed after a rewind");
        assert!(m.load(&last[..last.len() - 1]).is_err(), "cut short");
    }

    /// The console, in work RAM, lets the SuperFX count and sleeps until its
    /// IRQ, over and over. The IRQ vector comes from the ROM, or, while the
    /// chip has that, from the chip.
    fn superfx_machine() -> Machine {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x7FC0..0x7FD5].copy_from_slice(b"SUPERFX TEST         ");
        rom[0x7FD5..0x7FD7].copy_from_slice(&[0x20, 0x13]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0x7FEE..0x7FF0].copy_from_slice(&0x010Cu16.to_le_bytes());
        // Copy the program to $0200 and the handler to $010C.
        let start = [
            0x18, 0xFB, 0xE2, 0x30, 0xA2, 0x3F, // CLC; XCE; SEP #$30; LDX #$3F
            0xBD, 0x00, 0x81, 0x9D, 0x00, 0x02, 0xBD, 0x40, 0x81, 0x9D, 0x0C, 0x01, // LDA $8100,X; STA $0200,X; ...
            0xCA, 0x10, 0xF1, 0x4C, 0x00, 0x02, // DEX; BPL; JMP $0200
        ];
        rom[..start.len()].copy_from_slice(&start);
        let mut main = stores(&[(0x3034, 1), (0x303A, 0x18)]);
        main.push(0x58); // CLI
        main.extend(stores(&[(0x301E, 0), (0x301F, 0x80)])); // go
        main.extend([0xCB, 0xE6, 0x30, 0x80, 0xF1]); // WAI; INC $30; BRA
        rom[0x100..0x100 + main.len()].copy_from_slice(&main);
        // LDA $FFEA (ROM or vector); STA $32; LDA $3031; INC $31; RTI
        let irq = [0xAD, 0xEA, 0xFF, 0x85, 0x32, 0xAD, 0x31, 0x30, 0xE6, 0x31, 0x40];
        rom[0x140..0x140 + irq.len()].copy_from_slice(&irq);
        // LM R1, ($0010); INC R1; SM ($0010), R1; IBT R2, #60; DEC R2; BNE; NOP; STOP
        let chip = [
            0x3D, 0xF1, 0x10, 0, 0xD1, 0x3E, 0xF1, 0x10, 0, 0xA2, 60, 0xE2, 0x08, 0xFD, 0x01, 0x00,
        ];
        rom[0x8000..0x8000 + chip.len()].copy_from_slice(&chip);
        let mut m = Machine::new(Cartridge::from_sfc(&rom).unwrap());
        m.reset();
        m
    }

    #[test]
    fn the_superfx_and_the_cpu_take_turns() {
        let mut m = superfx_machine();
        m.run_frame();
        let (woken, irqs, rounds) = (m.wram[0x30], m.wram[0x31], m.cart.sram[0x10]);
        assert!((30..250).contains(&rounds), "{rounds} rounds");
        assert!(rounds.wrapping_sub(irqs) <= 1 && irqs.wrapping_sub(woken) <= 1, "{rounds} {irqs} {woken}");
        assert_eq!(m.wram[0x32], 0, "stopped, the chip gives the ROM back");
        // While it runs, ROM reads give its vectors, and RAM nothing.
        while !m.superfx_has_rom {
            let mut cpu = std::mem::take(&mut m.cpu);
            cpu.halted().then(|| cpu.set_irq(true));
            cpu.step(&mut m);
            m.cpu = cpu;
        }
        assert_eq!(m.map_read(0xFFEE), 0x0C);
        assert_eq!(m.map_read(0x00_8000), 0x00, "not the ROM's $18");
        m.map_write(0x3030, 0);
        assert_eq!(m.map_read(0x00_8000), 0x18);
    }

    #[test]
    fn superfx_states_continue_exactly() {
        let mut m = superfx_machine();
        for frame in 0..6 {
            let state = m.save();
            let mut copy = superfx_machine();
            copy.load(&state).unwrap();
            m.run_frame();
            copy.run_frame();
            assert!(m.save() == copy.save(), "frame {frame}");
        }
        m.chip_owed = 5; // as in the middle of a frame
        let last = m.save();
        m.chip_owed = 0;
        m.load(&last).unwrap();
        assert_eq!(m.chip_owed, 5);
        assert!(m.load(&last[..last.len() - 1]).is_err(), "cut short");
        m.reset();
        assert!(!m.chip_runs && !m.superfx_has_rom && m.map_read(0x00_8000) == 0x18);
    }

    /// The DSP-1 answers at its board's addresses, to the CPU and to DMA, and
    /// is part of a state.
    #[test]
    fn the_dsp1_is_on_the_bus() {
        for (map, size, data, status) in [
            (0x20, 0x8_0000, 0x30_8000, 0x30_C000),
            (0x20, 0x8_0000, 0xA0_BFFF, 0xBF_FFFF),
            (0x20, 0x20_0000, 0x60_0000, 0xEF_4000),
            (0x31, 0x8_0000, 0x00_6000, 0x9F_7FFF),
        ] {
            let mut rom = vec![0u8; size];
            let at = if map == 0x31 { 0xFFC0 } else { 0x7FC0 };
            rom[at..at + 21].copy_from_slice(b"DSP TEST             ");
            rom[at + 0x15..at + 0x19].copy_from_slice(&[map, 0x05, 9, 1]);
            rom[at + 0x3D] = 0x80;
            rom[at - 0x7FC0] = 0x18; // CLC, a likely first instruction
            let mut m = Machine::new(Cartridge::from_sfc(&rom).unwrap());
            m.reset();
            assert_eq!(m.map_read(status), 0x84, "{data:06X}");
            // Half of a multiplication by hand, saved, the rest by DMA.
            for b in [0x00, 0x00, 0x40] {
                m.map_write(data, b);
            }
            let state = m.save();
            m.reset();
            assert_eq!(m.map_read(status), 0x84, "a reset clears it");
            m.load(&state).unwrap();
            assert_eq!(m.map_read(status), 0x80);
            m.dma_awrite(data, 0x00);
            m.dma_awrite(data, 0x20);
            assert_eq!([m.dma_aread(data), m.dma_aread(data)], [0x00, 0x10]);
            assert_eq!(m.map_read(status), 0x84);
            // The save RAM is still there.
            let ram = if map == 0x31 { 0x20_6000 } else { 0x70_0000 };
            m.map_write(ram, 0x5A);
            assert_eq!(m.map_read(ram), 0x5A);
        }
    }

    /// The chip runs three times as fast as the CPU, also while the CPU
    /// sleeps.
    #[test]
    fn the_sa1_runs_at_three_times_the_speed() {
        let start = stores(&[(0x2203, 0x00), (0x2204, 0xC0), (0x2229, 0xFF), (0x2200, 0x00)]);
        // INC $20; BNE; INC $21; BRA: count to 65,536 on both.
        let count = [0xC2, 0x20, 0xE6, 0x20, 0x80, 0xFC];
        let chip = [&stores(&[(0x222A, 0xFF)])[..], &count].concat();
        for (tail, sleeps) in [(&count[..], false), (&[0xCB, 0x80, 0xFD][..], true)] {
            let mut m = sa1_machine(&[&start[..], tail].concat(), &chip, &[]);
            m.run_frame();
            let fast = u16::from_le_bytes([m.chip_read(0x3020).unwrap(), m.chip_read(0x3021).unwrap()]);
            // 16-bit INC dp takes 7 cycles, BRA 3, in a frame of 262 * 227.
            let want = 262 * 227 * 3 / 10;
            assert!((want - 60..=want).contains(&(fast as i32)), "{fast} of {want}");
            if !sleeps {
                let slow = u16::from_le_bytes([m.wram[0x20], m.wram[0x21]]) as i32;
                assert!((fast as i32 - 3 * slow).abs() < 60, "{fast} against {slow}");
            }
        }
    }

    /// Plain cartridges are not touched by any of it.
    #[test]
    fn plain_cartridges_have_no_sa1() {
        let mut m = test_machine(vec![0u8; 0x8000]);
        assert!(m.sa1.is_none() && m.chip_read(0x3000).is_none() && !m.chip_write(0x3000, 1));
    }

    /// A small LoROM program with a chip or none: `main` runs in emulation
    /// mode off, 8-bit A; `nmi` is its handler.
    fn program(chipset: u8, main: &[u8], nmi: &[u8], data: &[(usize, &[u8])]) -> Machine {
        let end = data.iter().map(|(at, bytes)| at + bytes.len()).max().unwrap_or(0);
        let mut rom = vec![0u8; end.next_power_of_two().max(0x1_0000)];
        rom[0x7FC0..0x7FD5].copy_from_slice(b"PROGRAM TEST         ");
        rom[0x7FD5..0x7FD7].copy_from_slice(&[0x20, chipset]);
        rom[0x7FEA..0x7FEC].copy_from_slice(&0x9000u16.to_le_bytes());
        rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[..4].copy_from_slice(&[0x18, 0xFB, 0xE2, 0x20]);
        rom[4..4 + main.len()].copy_from_slice(main);
        rom[0x1000..0x1000 + nmi.len()].copy_from_slice(nmi);
        for (at, bytes) in data {
            rom[*at..*at + bytes.len()].copy_from_slice(bytes);
        }
        let mut m = Machine::new(Cartridge::from_sfc(&rom).unwrap());
        m.reset();
        m
    }

    /// Street Fighter Alpha 2 waits for the VBlank flag with NMI on, while
    /// its handler clears it. Only a read just as VBlank starts sees it.
    #[test]
    fn a_wait_for_vblank_can_beat_the_nmi() {
        // LDA $4210; AND #$80; BEQ; INC $10; BRA
        let wait = [0xAD, 0x10, 0x42, 0x29, 0x80, 0xF0, 0xF9, 0xE6, 0x10, 0x80, 0xF5];
        let handler = [0xAD, 0x10, 0x42, 0xE6, 0x11, 0x40]; // LDA $4210; INC $11; RTI
        let mut m = program(0, &[&stores(&[(0x4200, 0x80)])[..], &wait].concat(), &handler, &[]);
        (0..60).for_each(|_| m.run_frame());
        assert!(m.wram[0x10] >= 5, "{} of 60", m.wram[0x10]);
        assert_eq!(m.wram[0x11], 60, "the NMI always comes");
        // Without NMI the loop sees each VBlank once.
        let mut m = program(0, &wait, &[], &[]);
        (0..60).for_each(|_| m.run_frame());
        assert_eq!(m.wram[0x10], 60);
    }

    /// The sound CPU keeps its pace however often the game looks at its
    /// ports, and is never behind when it does.
    #[test]
    fn looking_at_the_sound_ports_costs_no_time() {
        let clock = |m: &Machine| m.apu.cycles as i64 + m.apu.spc_pending;
        let mut idle = program(0, &[0x80, 0xFE], &[], &[]);
        let mut busy = program(0, &[0xAD, 0x40, 0x21, 0x8D, 0x41, 0x21, 0x80, 0xF8], &[], &[]);
        for _ in 0..10 {
            idle.run_frame();
            busy.run_frame();
        }
        // 32,040 samples of 32 cycles a second, at 60.0988 frames a second.
        let want = (10.0 * 32_040.0 * 32.0 / crate::pace::SNES_FPS) as i64;
        let (idle, now) = (clock(&idle), clock(&busy));
        assert!((idle - want).abs() < 20 && (now - want).abs() < 20, "{idle} {now} {want}");
        // Four cycles into LDA $2140, of which none is counted yet.
        busy.apu_pending = 0;
        let before = clock(&busy);
        busy.cycles_this_frame += 7;
        busy.map_read(0x2140);
        busy.map_read(0x2140);
        assert_eq!((clock(&busy) - before, busy.apu_ahead), (2, 7));
    }

    /// A DMA over the end of a frame takes its time from the next one, or the
    /// music would speed up.
    #[test]
    fn a_dma_over_the_end_of_a_frame_costs_no_time() {
        // Again and again 32 KB to $2180, most of a frame each.
        let dma = [(0x4300, 0), (0x4301, 0x80), (0x4304, 0), (0x4305, 0), (0x4306, 0x80), (0x420B, 1)];
        let mut code = stores(&dma);
        code.extend([0x80, (-(code.len() as i32) - 2) as u8]);
        let mut m = program(0, &code, &[], &[]);
        let mut samples = 0;
        for _ in 0..60 {
            m.run_frame();
            samples += m.apu.drain_samples().len() / 2;
        }
        // A second is 32,040 samples; one DMA can be over the end.
        let want = (60.0 * 32_040.0 / crate::pace::SNES_FPS) as i64;
        assert!((samples as i64 - want).abs() < 400, "{samples} {want}");
        m.reset();
        assert_eq!(m.line_cycles, 0, "a reset forgets it");
    }

    /// The console starts the CX4 and sleeps until its IRQ, over and over.
    fn cx4_machine() -> Machine {
        let mut main = stores(&[(0x7F4A, 0xC0)]);
        let round = [&stores(&[(0x7F4F, 0)])[..], &[0xCB, 0xE6, 0x30], &stores(&[(0x7F51, 1), (0x7F51, 0)])].concat();
        main.extend(&round);
        main.extend([0x80, (!(round.len() as u8 + 1))]);
        // A = R0 + 1; R0 = A; HALT
        program(0xF3, &main, &[], &[(0x4000, &[0x60, 0x60, 0x01, 0x84, 0x60, 0xE0, 0x00, 0xFC])])
    }

    #[test]
    fn the_cx4_and_the_cpu_take_turns() {
        let mut m = cx4_machine();
        m.run_frame();
        let rounds = m.map_read(0x7F80) as u32 | (m.map_read(0x7F81) as u32) << 8;
        assert_eq!(rounds as u8, m.wram[0x30].wrapping_add(rounds.wrapping_sub(m.wram[0x30] as u32) as u8 & 1));
        assert!(rounds > 1000, "{rounds}");
        // DMA sees its RAM.
        m.dma_awrite(0x6123, 0x5A);
        assert_eq!(m.dma_aread(0x6123), 0x5A);
        m.reset();
        assert!(!m.chip_runs && !m.chip_irq && m.map_read(0x7F80) == 0);
    }

    #[test]
    fn cx4_states_continue_exactly() {
        let mut m = cx4_machine();
        for frame in 0..4 {
            // Also in the middle of loading the program.
            if frame == 0 {
                m.map_write(0x7F4A, 0xC0);
                m.map_write(0x7F48, 1);
                m.run_chip(40, true);
                assert!(m.chip_runs);
            }
            let state = m.save();
            let mut copy = cx4_machine();
            copy.load(&state).unwrap();
            assert!(copy.save() == state && copy.chip_runs == m.chip_runs);
            m.run_frame();
            copy.run_frame();
            assert!(m.save() == copy.save(), "frame {frame}");
            assert!(m.load(&state[..state.len() - 1]).is_err(), "cut short");
            m = copy;
        }
        m.chip_owed = 5; // as in the middle of a frame
        let state = m.save();
        m.chip_owed = 0;
        m.load(&state).unwrap();
        assert_eq!(m.chip_owed, 5);
    }

    /// DMA from the S-DD1 unpacks once per transfer, and its blocks are part
    /// of a state.
    #[test]
    fn the_sdd1_unpacks_during_dma() {
        let mut m = program(0x43, &[0x80, 0xFE], &[], &[(0x2000, &[0xC0, 0, 0, 0]), (0x10_0000, &[0x99; 8])]);
        let copy = |m: &mut Machine| {
            // 8 bytes from $C02000, fixed, to WRAM at $1000.
            for (reg, value) in [(0x2181, 0), (0x2182, 0x10), (0x2183, 0), (0x4310, 0x08), (0x4311, 0x80), (0x4312, 0),
                (0x4313, 0x20), (0x4314, 0xC0), (0x4315, 8), (0x4316, 0), (0x420B, 2)] {
                m.map_write(reg, value);
            }
            m.wram[0x1000..0x1008].to_vec()
        };
        assert_eq!(copy(&mut m), [0xC0; 8], "plain");
        m.map_write(0x4800, 2);
        m.map_write(0x4801, 2);
        assert_eq!(copy(&mut m), [0; 8], "unpacked");
        assert_eq!(m.map_read(0x4801), 0);
        assert_eq!(copy(&mut m), [0xC0; 8], "plain again");
        // The ROM's second MiB in place of the first.
        assert_eq!(m.map_read(0xC0_0000), 0x18);
        m.map_write(0x4804, 1);
        assert_eq!(m.map_read(0xC0_0000), 0x99);
        m.map_write(0x4801, 2);
        let state = m.save();
        m.reset();
        assert_eq!((m.map_read(0x4804), m.map_read(0x4801), m.map_read(0xC0_0000)), (0, 0, 0x18));
        m.load(&state).unwrap();
        assert!(m.save() == state);
        assert_eq!((m.map_read(0x4804), m.map_read(0x4800), m.map_read(0x4801)), (1, 2, 2));
        assert_eq!(m.map_read(0xC0_0000), 0x99);
    }
}
