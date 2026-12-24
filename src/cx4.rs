//! The CX4 cartridge chip, as in Mega Man X2 and X3: a small processor (a
//! Hitachi HG51B S169) that turns and scales sprites and does geometry. Its
//! program is in the game's ROM.
//!
//! The instructions, the program cache and their timing follow ares
//! (`ares/component/processor/hg51b` and `ares/sfc/coprocessor/hitachidsp`,
//! see THIRD_PARTY.md). The numbers built into the chip are worked out here
//! from the formulas in fullsnes.
//!
//! The chip runs at 20 MHz. Loading a cache page and DMA happen at once, and
//! the chip is busy for the time they take. While it is, the console still
//! reads the ROM; the real one gets the chip's own vectors there, which the
//! games set to the same addresses.

use crate::cartridge::Cartridge;
use crate::state::{Reader, Writer};

/// The chip does `CLOCKS` / `PER_CYCLES` clocks in a CPU cycle: 20 MHz
/// against 21.477 MHz / 6.
const CLOCKS: i64 = 120_000;
const PER_CYCLES: i64 = 21_477;

const RAM_SIZE: usize = 0xC00;
const MASK: u32 = 0xFF_FFFF;
const SIGN: u32 = 0x80_0000;

pub struct Cx4 {
    /// Time the chip may still use, in 1 / `PER_CYCLES` clocks. Below zero it
    /// is busy with what it has already done.
    time: i64,
    ram: Box<[u8; RAM_SIZE]>,
    /// Two pages of program, and where each comes from.
    program: Box<[[u16; 256]; 2]>,
    page_addr: [u32; 2],
    page: usize,
    page_locks: [bool; 2],
    /// Load the page even if it is there already.
    preload: bool,
    load_page: bool,
    program_base: u32,
    start_bank: u16,
    start_pc: u8,

    halted: bool,
    /// A DMA from ROM to ROM or RAM to RAM hangs the chip.
    hung: bool,
    /// Clocks to sleep; 0 is until told otherwise.
    asleep: Option<u8>,

    dma: bool,
    dma_source: u32,
    dma_target: u32,
    dma_length: u16,

    /// A read and a write of the bus on their way: clocks left, address.
    bus_reads: bool,
    bus_writes: bool,
    bus_left: u8,
    bus_addr: u32,

    /// Clocks an access to the ROM and to RAM waits.
    rom_wait: u8,
    ram_wait: u8,
    /// $7F51: no IRQ when the program ends.
    irq_off: bool,
    irq_flag: bool,
    irq_line: bool,
    one_rom: bool,
    vectors: [u8; 32],

    // The processor's registers.
    bank: u16,
    pc: u8,
    stack: [u32; 8],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    a: u32,
    /// The bank a far jump goes to.
    p: u16,
    product: u64,
    bus_data: u32,
    bus_ptr: u32,
    rom_data: u32,
    ram_data: u32,
    ram_ptr: u32,
    r: [u32; 16],
}

impl Default for Cx4 {
    fn default() -> Self {
        Self {
            time: 0,
            ram: Box::new([0; RAM_SIZE]),
            program: Box::new([[0; 256]; 2]),
            page_addr: [0; 2],
            page: 0,
            page_locks: [false; 2],
            preload: false,
            load_page: false,
            program_base: 0,
            start_bank: 0,
            start_pc: 0,
            halted: true,
            hung: false,
            asleep: None,
            dma: false,
            dma_source: 0,
            dma_target: 0,
            dma_length: 0,
            bus_reads: false,
            bus_writes: false,
            bus_left: 0,
            bus_addr: 0,
            rom_wait: 3,
            ram_wait: 3,
            irq_off: false,
            irq_flag: false,
            irq_line: false,
            one_rom: true,
            vectors: [0; 32],
            bank: 0,
            pc: 0,
            stack: [0; 8],
            n: false,
            z: false,
            c: false,
            v: false,
            a: 0,
            p: 0,
            product: 0,
            bus_data: 0,
            bus_ptr: 0,
            rom_data: 0,
            ram_data: 0,
            ram_ptr: 0,
            r: [0; 16],
        }
    }
}

/// The 1,024 numbers in the chip: 1/n, square roots, and sine, arcsine,
/// tangent and cosine of a quarter turn.
fn numbers() -> &'static [u32; 1024] {
    static NUMBERS: std::sync::OnceLock<[u32; 1024]> = std::sync::OnceLock::new();
    NUMBERS.get_or_init(|| {
        std::array::from_fn(|i| {
            let n = (i & 0x7F) as f64;
            let angle = n * std::f64::consts::PI / 256.0;
            let value = match i >> 7 {
                0 | 1 => 8_388_608.0 / i as f64,
                2 | 3 => 1_048_576.0 * ((i & 0xFF) as f64).sqrt(),
                4 => 16_777_216.0 * angle.sin(),
                5 => 8_388_608.0 * (n / 128.0).asin() / std::f64::consts::FRAC_PI_2,
                6 => 65_536.0 * angle.tan(),
                _ => 16_777_216.0 * angle.cos(),
            };
            // tan(45 degrees) may come out a hair under 1.
            (value + 1e-6).min(MASK as f64) as u32
        })
    })
}

fn is_rom(addr: u32) -> bool {
    addr & 0x40_8000 == 0x8000 || addr >= 0xC0_0000
}

/// Save RAM, which neither game has.
fn is_ram(addr: u32) -> bool {
    addr & 0xF8_8000 == 0x70_0000
}

/// The chip's own RAM and registers: $6000-$7FFF in the system banks.
fn is_own(addr: u32) -> bool {
    addr & 0x40_E000 == 0x6000
}

fn set_byte(word: &mut u32, byte: u32, value: u8) {
    *word = *word & !(0xFF << (byte * 8)) | (value as u32) << (byte * 8);
}

impl Cx4 {
    /// The chip has something to do, or is not done with the last of it.
    pub fn running(&self) -> bool {
        self.time < 0 || self.active()
    }

    /// The IRQ line to the console.
    pub fn irq(&self) -> bool {
        self.irq_line
    }

    fn active(&self) -> bool {
        !self.hung
            && self.asleep != Some(0)
            && (self.asleep.is_some() || self.load_page || self.dma || self.bus_on() || !self.halted)
    }

    fn bus_on(&self) -> bool {
        self.bus_reads || self.bus_writes
    }

    /// Run for `cycles` CPU cycles, or only until the chip is done; returns
    /// the cycles it ran.
    pub fn run(&mut self, cart: &mut Cartridge, cycles: u32) -> u32 {
        self.time += cycles as i64 * CLOCKS;
        while self.time > 0 {
            if !self.active() {
                let left = std::mem::take(&mut self.time);
                return cycles - ((left / CLOCKS) as u32).min(cycles);
            }
            if let Some(clocks) = self.asleep.take() {
                self.step(cart, clocks as u32);
            } else if self.load_page {
                self.find_page(cart);
            } else if self.dma {
                self.copy(cart);
            } else if self.halted {
                self.step(cart, 1);
            } else {
                self.instruction(cart);
            }
        }
        cycles
    }

    /// A read by the console, when it is of the chip.
    pub fn snes_read(&self, addr: u32) -> Option<u8> {
        is_own(addr).then(|| self.own_read(addr))
    }

    /// Offer a write by the console; true when the chip took it.
    pub fn snes_write(&mut self, addr: u32, value: u8) -> bool {
        if is_own(addr) {
            self.own_write(addr, value);
        }
        is_own(addr)
    }

    fn own_read(&self, addr: u32) -> u8 {
        if addr & 0xC00 != 0xC00 {
            return self.ram[addr as usize & 0xFFF];
        }
        let byte = |word: u32, first: u32| (word >> (((addr & 0x3FF) - first) * 8)) as u8;
        match addr & 0x3FF {
            0x340..=0x342 => byte(self.dma_source, 0x340),
            0x343..=0x344 => byte(self.dma_length as u32, 0x343),
            0x345..=0x347 => byte(self.dma_target, 0x345),
            0x348 => self.page as u8,
            0x349..=0x34B => byte(self.program_base, 0x349),
            0x34C => self.page_locks[0] as u8 | (self.page_locks[1] as u8) << 1,
            0x34D..=0x34E => byte(self.start_bank as u32, 0x34D),
            0x34F => self.start_pc,
            0x350 => self.ram_wait | self.rom_wait << 4,
            0x351 => self.irq_off as u8,
            0x352 => self.one_rom as u8,
            0x353..=0x35F => {
                let busy = self.time < 0 || self.load_page || self.dma || self.bus_left != 0;
                self.asleep.is_some() as u8
                    | (self.irq_flag as u8) << 1
                    | ((busy || !self.halted) as u8) << 6
                    | (busy as u8) << 7
            }
            0x360..=0x37F => self.vectors[addr as usize & 0x1F],
            n @ (0x380..=0x3AF | 0x3C0..=0x3EF) => {
                let n = n & 0x3F;
                (self.r[n as usize / 3] >> (n % 3 * 8)) as u8
            }
            _ => 0,
        }
    }

    fn own_write(&mut self, addr: u32, value: u8) {
        if addr & 0xC00 != 0xC00 {
            self.ram[addr as usize & 0xFFF] = value;
            return;
        }
        match addr & 0x3FF {
            n @ 0x340..=0x342 => set_byte(&mut self.dma_source, n - 0x340, value),
            0x343 => self.dma_length = self.dma_length & 0xFF00 | value as u16,
            0x344 => self.dma_length = self.dma_length & 0x00FF | (value as u16) << 8,
            n @ 0x345..=0x347 => {
                set_byte(&mut self.dma_target, n - 0x345, value);
                self.dma |= n == 0x347 && self.halted;
            }
            0x348 => {
                self.page = value as usize & 1;
                if self.halted {
                    self.bank = self.start_bank;
                    self.preload = true;
                    self.load_page = true;
                }
            }
            n @ 0x349..=0x34B => set_byte(&mut self.program_base, n - 0x349, value),
            0x34C => self.page_locks = [value & 1 != 0, value & 2 != 0],
            0x34D => self.start_bank = self.start_bank & 0x7F00 | value as u16,
            0x34E => self.start_bank = self.start_bank & 0x00FF | (value as u16 & 0x7F) << 8,
            0x34F => {
                self.start_pc = value;
                if self.halted {
                    self.halted = false;
                    self.bank = self.start_bank;
                    self.pc = value;
                }
            }
            0x350 => (self.ram_wait, self.rom_wait) = (value & 7, value >> 4 & 7),
            0x351 => {
                self.irq_off = value & 1 != 0;
                if self.irq_off {
                    (self.irq_flag, self.irq_line) = (false, false);
                }
            }
            0x352 => self.one_rom = value & 1 != 0,
            0x353 => (self.hung, self.halted) = (false, true),
            n @ 0x355..=0x35C => self.asleep = Some((n - 0x355) as u8 * 32),
            0x35D => self.asleep = None,
            0x35E => self.irq_flag = false,
            n @ 0x360..=0x37F => self.vectors[n as usize & 0x1F] = value,
            n @ (0x380..=0x3AF | 0x3C0..=0x3EF) => {
                let n = n & 0x3F;
                set_byte(&mut self.r[n as usize / 3], n % 3, value);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // The chip's bus
    // ------------------------------------------------------------------

    fn read(&self, cart: &Cartridge, addr: u32) -> u8 {
        match () {
            _ if is_rom(addr) => cart.read_rom(addr),
            _ if is_ram(addr) => cart.read_sram(addr),
            _ if is_own(addr) => self.own_read(addr),
            _ => 0,
        }
    }

    fn write(&mut self, cart: &mut Cartridge, addr: u32, value: u8) {
        if is_ram(addr) {
            cart.write_sram(addr, value);
        } else if is_own(addr) {
            self.own_write(addr, value);
        }
    }

    /// Clocks one access to `addr` takes.
    fn wait(&self, addr: u32) -> u32 {
        match () {
            _ if is_rom(addr) => 1 + self.rom_wait as u32,
            _ if is_ram(addr) => 1 + self.ram_wait as u32,
            _ => 0,
        }
    }

    /// Let time pass, in which an access under way may finish.
    fn step(&mut self, cart: &mut Cartridge, clocks: u32) {
        self.time -= clocks as i64 * PER_CYCLES;
        if self.bus_left as u32 > clocks {
            self.bus_left -= clocks as u8;
            return;
        }
        self.bus_left = 0;
        if std::mem::take(&mut self.bus_reads) {
            self.bus_data = self.read(cart, self.bus_addr) as u32;
        }
        if std::mem::take(&mut self.bus_writes) {
            self.write(cart, self.bus_addr, self.bus_data as u8);
        }
    }

    fn copy(&mut self, cart: &mut Cartridge) {
        for i in 0..self.dma_length as u32 {
            let (from, to) = ((self.dma_source + i) & MASK, (self.dma_target + i) & MASK);
            if (is_rom(from) && is_rom(to)) || (is_ram(from) && is_ram(to)) {
                self.hung = true;
                return;
            }
            self.step(cart, self.wait(from));
            let value = self.read(cart, from);
            self.step(cart, self.wait(to));
            self.write(cart, to, value);
        }
        self.dma = false;
    }

    /// Make `page` the one with the current bank, and load it if it is in
    /// neither; false when both are locked.
    fn find_page(&mut self, cart: &mut Cartridge) -> bool {
        let found = self.look_for_page(cart);
        self.load_page = false;
        found
    }

    fn look_for_page(&mut self, cart: &mut Cartridge) -> bool {
        let addr = (self.program_base + self.bank as u32 * 512) & MASK;
        if !std::mem::take(&mut self.preload) {
            for _ in 0..2 {
                if self.page_addr[self.page] == addr {
                    return true;
                }
                self.page ^= 1;
            }
            // Load into the page not in use, unless it is locked.
            self.page ^= 1;
            if self.page_locks[self.page] {
                self.page ^= 1;
            }
            if self.page_locks[self.page] {
                return false;
            }
        }
        self.page_addr[self.page] = addr;
        for i in 0..256 {
            let mut word = 0;
            for byte in 0..2 {
                let at = (addr + i * 2 + byte) & MASK;
                self.step(cart, self.wait(at));
                word |= (self.read(cart, at) as u16) << (byte * 8);
            }
            self.program[self.page][i as usize] = word;
        }
        true
    }

    // ------------------------------------------------------------------
    // The processor
    // ------------------------------------------------------------------

    fn halt(&mut self) {
        self.halted = true;
        if !self.irq_off {
            (self.irq_flag, self.irq_line) = (true, true);
        }
    }

    /// Step the program counter; the second page follows the first.
    fn advance(&mut self, cart: &mut Cartridge) {
        self.pc = self.pc.wrapping_add(1);
        if self.pc != 0 {
            return;
        }
        if self.page == 1 {
            return self.halt();
        }
        self.page = 1;
        if self.page_locks[1] {
            return self.halt();
        }
        self.bank = self.p;
        if !self.find_page(cart) {
            self.halt();
        }
    }

    fn register(&mut self, n: u16) -> u32 {
        const FIXED: [u32; 16] = [
            0x000000, 0xFFFFFF, 0x00FF00, 0xFF0000, 0x00FFFF, 0xFFFF00, 0x800000, 0x7FFFFF,
            0x008000, 0x007FFF, 0xFF7FFF, 0xFFFF7F, 0x010000, 0xFEFFFF, 0x000100, 0x00FEFF,
        ];
        match n & 0x7F {
            0x01 => (self.product >> 24) as u32 & MASK,
            0x02 => self.product as u32 & MASK,
            0x03 => self.bus_data,
            0x08 => self.rom_data,
            0x0C => self.ram_data,
            0x13 => self.bus_ptr,
            0x1C => self.ram_ptr,
            0x20 => self.pc as u32,
            0x28 => self.p as u32,
            n @ (0x2E | 0x2F) => {
                self.access(n == 0x2F, false);
                0
            }
            n @ 0x50..=0x5F => FIXED[n as usize & 15],
            n @ 0x60..=0x7F => self.r[n as usize & 15],
            _ => 0,
        }
    }

    fn set_register(&mut self, n: u16, value: u32) {
        match n & 0x7F {
            0x01 => self.product = self.product & MASK as u64 | (value as u64) << 24,
            0x02 => self.product = self.product & !(MASK as u64) | value as u64,
            0x03 => self.bus_data = value,
            0x08 => self.rom_data = value,
            0x0C => self.ram_data = value,
            0x13 => self.bus_ptr = value,
            0x1C => self.ram_ptr = value,
            0x20 => self.pc = value as u8,
            0x28 => self.p = value as u16 & 0x7FFF,
            n @ (0x2E | 0x2F) => self.access(n == 0x2F, true),
            n @ 0x60..=0x7F => self.r[n as usize & 15] = value,
            _ => {}
        }
    }

    /// Start to read or write the bus at `bus_ptr`.
    fn access(&mut self, ram: bool, write: bool) {
        if write { self.bus_writes = true } else { self.bus_reads = true }
        self.bus_left = if ram { self.ram_wait } else { self.rom_wait };
        self.bus_addr = self.bus_ptr;
    }

    fn flags(&mut self, value: u32) -> u32 {
        let value = value & MASK;
        self.n = value & SIGN != 0;
        self.z = value == 0;
        value
    }

    fn add(&mut self, x: u32, y: u32) -> u32 {
        let sum = x + y;
        self.c = sum > MASK;
        self.v = !(x ^ y) & (x ^ sum) & SIGN != 0;
        self.flags(sum)
    }

    fn sub(&mut self, x: u32, y: u32) -> u32 {
        let difference = x.wrapping_sub(y);
        self.c = x >= y;
        self.v = !(x ^ y) & (x ^ difference) & SIGN != 0;
        self.flags(difference)
    }

    fn jump(&mut self, cart: &mut Cartridge, op: u16, call: bool) {
        if call {
            self.stack.rotate_right(1);
            self.stack[0] = (self.bank as u32) << 8 | self.pc as u32;
        }
        if op & 0x200 != 0 {
            self.bank = self.p;
        }
        self.pc = op as u8;
        self.step(cart, 2);
    }

    /// The chip's RAM address of a transfer; $C00-$FFF repeats $800-$BFF.
    fn ram_at(&self, op: u16) -> usize {
        let at = if op & 0x400 != 0 { self.ram_ptr + (op as u32 & 0xFF) } else { self.a } as usize & 0xFFF;
        if at >= RAM_SIZE { at - 0x400 } else { at }
    }

    fn instruction(&mut self, cart: &mut Cartridge) {
        if !self.find_page(cart) {
            return self.halt();
        }
        let op = self.program[self.page][self.pc as usize];
        self.advance(cart);
        self.step(cart, 1);
        let group = op >> 10;
        match group {
            // JMP and JSR: always, equal, carry, minus, overflow.
            0x02..=0x06 | 0x0A..=0x0E => {
                let take = match group & 7 {
                    2 => true,
                    3 => self.z,
                    4 => self.c,
                    5 => self.n,
                    _ => self.v,
                };
                if take {
                    self.jump(cart, op, group >= 0x0A);
                }
            }
            // WAIT for the bus
            0x07 if self.bus_on() => self.step(cart, self.bus_left as u32),
            // SKIP the next instruction
            0x09 => {
                let flag = [self.v, self.c, self.z, self.n][(op >> 8 & 3) as usize];
                if flag == (op & 1 != 0) {
                    self.advance(cart);
                    self.step(cart, 1);
                }
            }
            // RTS
            0x0F => {
                let to = std::mem::take(&mut self.stack[0]);
                self.stack.rotate_left(1);
                (self.bank, self.pc) = ((to >> 8) as u16, to as u8);
                self.step(cart, 2);
            }
            // INC the bus pointer
            0x10 => self.bus_ptr = (self.bus_ptr + 1) & MASK,
            // Arithmetic and logic on A, shifted left by 0, 1, 8 or 16, and
            // a register or a number.
            0x12..=0x15 | 0x20..=0x25 | 0x28..=0x2F => {
                let y = if group & 1 != 0 { op as u32 & 0xFF } else { self.register(op) };
                let x = self.a << [0, 1, 8, 16][(op >> 8 & 3) as usize] & MASK;
                match group >> 1 {
                    0x09 => _ = self.sub(y, x),
                    0x0A => _ = self.sub(x, y),
                    0x10 => self.a = self.add(x, y),
                    0x11 => self.a = self.sub(y, x),
                    0x12 => self.a = self.sub(x, y),
                    0x14 => self.a = self.flags(!x ^ y),
                    0x15 => self.a = self.flags(x ^ y),
                    0x16 => self.a = self.flags(x & y),
                    _ => self.a = self.flags(x | y),
                }
            }
            // Widen a signed byte or word
            0x16 => match op >> 8 & 3 {
                1 => self.a = self.flags(self.a as i8 as u32),
                2 => self.a = self.flags(self.a as i16 as u32),
                _ => {}
            },
            // LD from a register or a number
            0x18 | 0x19 => {
                let target = op >> 8 & 3;
                let value = match group {
                    0x19 => op as u32 & 0xFF,
                    _ if target == 3 => self.r[op as usize & 15],
                    _ => self.register(op),
                };
                match target {
                    0 => self.a = value,
                    1 => self.bus_data = value,
                    2 => self.bus_ptr = value,
                    _ => self.p = value as u16 & 0x7FFF,
                }
            }
            // A byte from RAM, or to it
            0x1A | 0x1B if op & 0x300 != 0x300 => {
                let value = self.ram[self.ram_at(op)];
                set_byte(&mut self.ram_data, op as u32 >> 8 & 3, value);
            }
            0x3A | 0x3B if op & 0x300 != 0x300 => {
                let at = self.ram_at(op);
                self.ram[at] = (self.ram_data >> ((op >> 8 & 3) * 8)) as u8;
            }
            // A number of the built-in table
            0x1C => self.rom_data = numbers()[self.a as usize & 0x3FF],
            0x1D => self.rom_data = numbers()[op as usize & 0x3FF],
            // LD half of the far bank
            0x1F => match op >> 8 & 3 {
                0 => self.p = self.p & 0x7F00 | op & 0xFF,
                1 => self.p = self.p & 0x00FF | (op & 0x7F) << 8,
                _ => {}
            },
            // MUL, signed
            0x26 | 0x27 => {
                let y = if group & 1 != 0 { op as u32 & 0xFF } else { self.register(op) };
                let signed = |n: u32| ((n << 8) as i32 >> 8) as i64;
                self.product = (signed(self.a) * signed(y)) as u64 & 0xFFFF_FFFF_FFFF;
            }
            // SHR, ASR, ROR, SHL
            0x30..=0x37 => {
                let by = if group & 1 != 0 { op as u32 } else { self.register(op) } & 31;
                let by = if by > 24 { 0 } else { by };
                self.a = match group >> 1 & 3 {
                    0 => self.flags(self.a >> by),
                    1 => self.flags(((self.a << 8) as i32 >> 8 >> by) as u32),
                    2 => self.flags(self.a >> by | self.a << (24 - by)),
                    _ => self.flags(self.a << by),
                };
            }
            // ST
            0x38 => match op >> 8 & 3 {
                0 => self.set_register(op, self.a),
                1 => self.set_register(op, self.bus_data),
                _ => {}
            },
            // SWAP
            0x3C => std::mem::swap(&mut self.a, &mut self.r[op as usize & 15]),
            // CLEAR
            0x3E => (self.a, self.p, self.ram_data, self.ram_ptr) = (0, 0, 0, 0),
            0x3F => self.halt(),
            // NOP
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Save states
    // ------------------------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.u64(self.time as u64);
        w.bytes(&self.ram[..]);
        w.u16s(self.program.as_flattened());
        w.u32s(&self.page_addr);
        w.u8(self.page as u8);
        w.u32s(&self.stack);
        w.u32s(&self.r);
        w.bytes(&self.vectors);
        w.u64(self.product);
        for v in [
            self.program_base, self.dma_source, self.dma_target, self.bus_addr, self.a, self.bus_data,
            self.bus_ptr, self.rom_data, self.ram_data, self.ram_ptr,
        ] {
            w.u32(v);
        }
        for v in [self.start_bank, self.dma_length, self.bank, self.p] {
            w.u16(v);
        }
        for v in [self.start_pc, self.bus_left, self.rom_wait, self.ram_wait, self.pc] {
            w.u8(v);
        }
        w.bool(self.asleep.is_some());
        w.u8(self.asleep.unwrap_or(0));
        for v in [
            self.bus_reads, self.bus_writes, self.page_locks[0], self.page_locks[1], self.preload, self.load_page, self.halted, self.hung,
            self.dma, self.irq_off, self.irq_flag, self.irq_line, self.one_rom, self.n, self.z, self.c, self.v,
        ] {
            w.bool(v);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.time = (r.u64()? as i64).clamp(-CLOCKS * 0x10_0000, CLOCKS);
        self.ram.copy_from_slice(r.bytes(RAM_SIZE)?);
        for word in self.program.as_flattened_mut() {
            *word = r.u16()?;
        }
        for v in self.page_addr.iter_mut() {
            *v = r.u32()? & MASK;
        }
        self.page = r.u8()? as usize & 1;
        for v in self.stack.iter_mut().chain(&mut self.r) {
            *v = r.u32()? & MASK;
        }
        self.vectors.copy_from_slice(r.bytes(32)?);
        self.product = r.u64()? & 0xFFFF_FFFF_FFFF;
        for v in [
            &mut self.program_base, &mut self.dma_source, &mut self.dma_target, &mut self.bus_addr, &mut self.a,
            &mut self.bus_data, &mut self.bus_ptr, &mut self.rom_data, &mut self.ram_data, &mut self.ram_ptr,
        ] {
            *v = r.u32()? & MASK;
        }
        for v in [&mut self.start_bank, &mut self.dma_length, &mut self.bank, &mut self.p] {
            *v = r.u16()?;
        }
        for v in [&mut self.start_pc, &mut self.bus_left, &mut self.rom_wait, &mut self.ram_wait, &mut self.pc] {
            *v = r.u8()?;
        }
        let (sleeps, clocks) = (r.bool()?, r.u8()?);
        self.asleep = sleeps.then_some(clocks);
        let [lock0, lock1] = &mut self.page_locks;
        for v in [
            &mut self.bus_reads, &mut self.bus_writes, lock0, lock1, &mut self.preload, &mut self.load_page, &mut self.halted, &mut self.hung, &mut self.dma,
            &mut self.irq_off, &mut self.irq_flag, &mut self.irq_line, &mut self.one_rom, &mut self.n, &mut self.z,
            &mut self.c, &mut self.v,
        ] {
            *v = r.bool()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cart(program: &[u16]) -> Cartridge {
        let mut rom = vec![0u8; 0x1_0000];
        rom[0x7FD5..0x7FD7].copy_from_slice(&[0x20, 0xF3]);
        rom[0x7FFD] = 0x80;
        for (to, op) in rom[0x4000..].chunks_mut(2).zip(program) {
            to.copy_from_slice(&op.to_le_bytes());
        }
        let cart = Cartridge::from_image(&rom).unwrap();
        assert!(cart.cx4 && cart.sram.is_empty());
        cart
    }

    /// A chip that has just been told to run the program at $00C000.
    fn started() -> Cx4 {
        let mut chip = Cx4::default();
        assert!(!chip.running());
        for (addr, value) in [(0x7F4A, 0xC0), (0x7F4F, 0)] {
            assert!(chip.snes_write(addr, value));
        }
        chip
    }

    fn word(chip: &Cx4, r: u32) -> u32 {
        (0..3).fold(0, |word, i| word | (chip.snes_read(0x7F80 + r * 3 + i).unwrap() as u32) << (i * 8))
    }

    /// The bytes of the table in a real chip add up to $054336, which Mega
    /// Man X2's own test checks. The hash was taken from a table whose
    /// SHA-256 is that of the chip (ae8d4d19...).
    #[test]
    fn the_numbers_are_those_of_the_chip() {
        let bytes = || numbers().iter().flat_map(|n| n.to_le_bytes().into_iter().take(3));
        assert_eq!(bytes().map(u32::from).sum::<u32>(), 0x05_4336);
        let hash = bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01B3));
        assert_eq!(hash, 0x7BCE_BA0F_11E0_C283);
    }

    #[test]
    fn it_calculates_and_keeps_its_ram() {
        let mut cart = cart(&[
            0x6060, 0x9861, 0x0000, // A = R0; A * R1
            0x6002, 0xE062, 0x6001, 0xE063, // R2 = low, R3 = high
            0x7480, 0x6008, 0xE064, // R4 = number $080
            0x280C, 0xFC00, // JSR 12; HALT
            0x6455, 0xE00C, 0x6410, 0xE01C, 0xEC03, 0x3C00, // ram[$010 + 3] = $55; RTS
        ]);
        let mut chip = started();
        chip.own_write(0x7F80, 0xFE);
        chip.own_write(0x7F81, 0xFF);
        chip.own_write(0x7F82, 0xFF); // R0 = -2
        chip.own_write(0x7F83, 100);
        assert!(chip.running() && chip.snes_read(0x7F5E).unwrap() & 0x40 != 0);
        let ran = chip.run(&mut cart, 10_000);
        assert!((300..500).contains(&ran), "{ran} cycles, most to load the program");
        assert!(!chip.running() && chip.irq() && chip.snes_read(0x7F5E) == Some(2));
        assert_eq!([2, 3, 4].map(|r| word(&chip, r)), [0xFF_FF38, 0xFF_FFFF, 0x01_0000]);
        assert_eq!(chip.snes_read(0x6013), Some(0x55));
        chip.own_write(0x7F51, 1);
        assert!(!chip.irq());
        assert!(chip.snes_read(0x8000).is_none() && !chip.snes_write(0x40_6000, 0));
    }

    /// 20 MHz against the 3.58 of the CPU, and busy while it loads and copies.
    #[test]
    fn it_takes_its_time() {
        let mut cart = cart(&[0x6060, 0x8401, 0xE060, 0x0800]); // count in R0, 6 clocks a round
        let mut chip = started();
        chip.run(&mut cart, PER_CYCLES as u32);
        assert_eq!(word(&chip, 0), (CLOCKS as u32 - 2048 + 3) / 6);

        let mut chip = Cx4::default();
        for (addr, value) in [(0x7F41, 0xC0), (0x7F44, 8), (0x7F46, 0x60), (0x7F47, 0)] {
            chip.snes_write(addr, value);
        }
        let busy = |chip: &Cx4| chip.snes_read(0x7F5E).unwrap() & 0xC0;
        assert_eq!(busy(&chip), 0xC0);
        chip.run(&mut cart, 1);
        assert_eq!((chip.ram[0], busy(&chip)), (0x60, 0xC0), "copied, but not ready");
        // 2,048 bytes of 4 clocks from ROM.
        let ran = chip.run(&mut cart, 5_000);
        assert!((1460..1470).contains(&ran), "{ran}");
        assert_eq!(busy(&chip), 0);
    }

    /// A byte from the ROM comes through the bus some clocks later.
    #[test]
    fn it_reads_the_bus() {
        let mut cart = cart(&[
            0x6058, 0xE013, 0x612E, 0x4000, 0x1C00, 0x6003, 0xE060, // R0 = [$008000]
            0x6013, 0xE061, 0xFC00,
        ]);
        cart.rom[0] = 0xA7;
        let mut chip = started();
        chip.run(&mut cart, 1000);
        assert_eq!([0, 1].map(|r| word(&chip, r)), [0xA7, 0x8001]);
    }
}
