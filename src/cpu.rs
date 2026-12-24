//! The WDC 65816 (Ricoh 5A22) CPU core.
//!
//! The CPU is bus-agnostic: [`Bus`] supplies memory, and every bus access
//! costs one cycle, counted by the `Bus` implementation (the machine uses the
//! cycle count to clock the PPU and APU). The decode table (`decode.rs`) is
//! generated from the opcode map; each opcode maps to one of a few handlers.
//!
//! Semantics and bus ordering follow the WDC datasheet and the cycle-level
//! behaviour checked by the SingleStepTests 65816 vectors (native and
//! emulation mode): dummy reads, the order of the two halves of a 16-bit
//! access, and the M/X width adjustments.

use crate::decode::*;

/// Memory bus seen by the CPU. Each call is one CPU cycle.
pub trait Bus {
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, value: u8);
    /// An internal cycle: no memory traffic, still costs one cycle.
    fn idle(&mut self);
}

const CARRY: u8 = 0x01;
const ZERO: u8 = 0x02;
const IRQ_DISABLE: u8 = 0x04;
const DECIMAL: u8 = 0x08;
const INDEX_8: u8 = 0x10;
const MEM_8: u8 = 0x20;
const OVERFLOW: u8 = 0x40;
const NEGATIVE: u8 = 0x80;

const VECTOR_NMI_E: u16 = 0xFFFA;
const VECTOR_IRQ_E: u16 = 0xFFFE;
const VECTOR_NMI: u16 = 0xFFEA;
const VECTOR_IRQ: u16 = 0xFFEE;
const VECTOR_BRK: u16 = 0xFFE6;
const VECTOR_BRK_E: u16 = 0xFFFE;
const VECTOR_COP: u16 = 0xFFE4;
const VECTOR_COP_E: u16 = 0xFFF4;
const VECTOR_RESET: u16 = 0xFFFC;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub c: u16,
    pub x: u16,
    pub y: u16,
    pub s: u16,
    pub d: u16,
    pub pc: u16,
    pub pbr: u8,
    pub dbr: u8,
    pub p: u8,
    pub e: bool,
    pub wai: bool,
    pub stp: bool,
    pub irq_line: bool,
    pub nmi_pending: bool,
    pub irq_pending: bool,
    pub reset_pending: bool,
    /// Set by an interrupt-taking step: the machine uses it to know an
    /// interrupt (not an opcode) ran.
    pub in_interrupt: bool,
}

/// The opcode handlers for one bus type: `Cpu::run_op` for each opcode.
struct Ops<B: ?Sized>(std::marker::PhantomData<B>);

macro_rules! op_table {
    ($($hi:literal)*) => { [$(
        Cpu::run_op::<B, { $hi * 8 }>, Cpu::run_op::<B, { $hi * 8 + 1 }>,
        Cpu::run_op::<B, { $hi * 8 + 2 }>, Cpu::run_op::<B, { $hi * 8 + 3 }>,
        Cpu::run_op::<B, { $hi * 8 + 4 }>, Cpu::run_op::<B, { $hi * 8 + 5 }>,
        Cpu::run_op::<B, { $hi * 8 + 6 }>, Cpu::run_op::<B, { $hi * 8 + 7 }>,
    )*] };
}

impl<B: Bus + ?Sized> Ops<B> {
    const TABLE: [fn(&mut Cpu, &mut B); 256] = op_table!(
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
    );
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        let mut cpu = Self {
            c: 0,
            x: 0,
            y: 0,
            s: 0x01FF,
            d: 0,
            pc: 0,
            pbr: 0,
            dbr: 0,
            p: MEM_8 | INDEX_8 | IRQ_DISABLE,
            e: true,
            wai: false,
            stp: false,
            irq_line: false,
            nmi_pending: false,
            irq_pending: false,
            reset_pending: true,
            in_interrupt: false,
        };
        cpu.reset();
        cpu
    }

    /// Power-on / reset state: emulation mode 6502-compatible, I set.
    pub fn reset(&mut self) {
        self.c = 0;
        self.x = 0;
        self.y = 0;
        self.d = 0;
        self.dbr = 0;
        self.pbr = 0;
        self.p = MEM_8 | INDEX_8 | IRQ_DISABLE;
        self.e = true;
        self.wai = false;
        self.stp = false;
        self.irq_line = false;
        self.nmi_pending = false;
        self.irq_pending = false;
        self.reset_pending = true;
        self.in_interrupt = false;
    }

    /// Run the reset sequence: seven idle cycles, then PC from $00FFFC.
    pub fn reset_sequence<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        self.e = true;
        self.p = MEM_8 | INDEX_8 | IRQ_DISABLE;
        self.s = 0x01FF;
        self.pc = 0;
        self.pbr = 0;
        self.d = 0;
        self.dbr = 0;
        for _ in 0..7 {
            bus.idle();
        }
        let lo = bus.read(VECTOR_RESET as u32) as u16;
        let hi = bus.read(VECTOR_RESET as u32 + 1) as u16;
        self.pc = lo | (hi << 8);
        self.reset_pending = false;
    }

    #[inline]
    pub fn flag(&self, bit: u8) -> bool {
        self.p & bit != 0
    }

    #[inline]
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.p |= bit;
        } else {
            self.p &= !bit;
        }
    }

    #[inline]
    fn set_nz8(&mut self, v: u8) {
        self.p = (self.p & !(ZERO | NEGATIVE)) | (if v == 0 { ZERO } else { 0 }) | (v & 0x80);
    }

    #[inline]
    fn set_nz16(&mut self, v: u16) {
        self.p = (self.p & !(ZERO | NEGATIVE))
            | (if v == 0 { ZERO } else { 0 })
            | (((v >> 8) & 0x80) as u8);
    }

    #[inline]
    pub fn m8(&self) -> bool {
        self.p & MEM_8 != 0
    }

    #[inline]
    pub fn x8(&self) -> bool {
        self.p & INDEX_8 != 0
    }

    #[inline]
    fn a8(&self) -> u8 {
        self.c as u8
    }

    /// With M=1 the accumulator's high byte (B) is untouched by 8-bit ALU
    /// operations and loads; it only changes through XBA, TCD, PLB...
    #[inline]
    fn set_a8(&mut self, v: u8) {
        self.c = (self.c & 0xFF00) | v as u16;
    }

    #[inline]
    fn x_val(&self) -> u16 {
        if self.x8() { self.x & 0xFF } else { self.x }
    }

    #[inline]
    fn y_val(&self) -> u16 {
        if self.x8() { self.y & 0xFF } else { self.y }
    }

    #[inline]
    fn set_x(&mut self, v: u16) {
        self.x = if self.x8() { v & 0xFF } else { v };
    }

    #[inline]
    fn set_y(&mut self, v: u16) {
        self.y = if self.x8() { v & 0xFF } else { v };
    }

    // --- bus helpers -------------------------------------------------------

    #[inline]
    fn fetch<B: Bus + ?Sized>(&mut self, bus: &mut B) -> u8 {
        let addr = ((self.pbr as u32) << 16) | self.pc as u32;
        let v = bus.read(addr);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn fetch16<B: Bus + ?Sized>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        lo | (hi << 8)
    }

    #[inline]
    fn push<B: Bus + ?Sized>(&mut self, bus: &mut B, v: u8) {
        bus.write(self.s as u32, v);
        if self.e {
            self.s = (self.s & 0xFF00) | ((self.s as u8).wrapping_sub(1)) as u16;
        } else {
            self.s = self.s.wrapping_sub(1);
        }
    }

    #[inline]
    fn pull<B: Bus + ?Sized>(&mut self, bus: &mut B) -> u8 {
        if self.e {
            self.s = (self.s & 0xFF00) | ((self.s as u8).wrapping_add(1)) as u16;
        } else {
            self.s = self.s.wrapping_add(1);
        }
        bus.read(self.s as u32)
    }

    #[inline]
    fn pull16<B: Bus + ?Sized>(&mut self, bus: &mut B) -> u16 {
        let lo = self.pull(bus) as u16;
        let hi = self.pull(bus) as u16;
        lo | (hi << 8)
    }

    /// Direct-page address of `off + extra` with the emulation-mode quirks.
    #[inline]
    fn dp_addr(&self, off: u32, extra: u32) -> u32 {
        if self.e && (self.d & 0xFF) == 0 {
            (self.d as u32) | ((off + extra) & 0xFF)
        } else {
            (self.d as u32).wrapping_add(off).wrapping_add(extra) & 0xFFFF
        }
    }

    #[inline]
    fn read_dp<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32, extra: u32) -> u8 {
        let addr = self.dp_addr(off, extra);
        bus.read(addr)
    }

    #[inline]
    fn write_dp<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32, extra: u32, v: u8) {
        let addr = self.dp_addr(off, extra);
        bus.write(addr, v);
    }

    /// The (dp,X) read: emulation mode with D.l != 0 wraps the high byte of
    /// the pointer inside the page.
    #[inline]
    fn read_dpx<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32, idx: u32, extra: u32) -> u8 {
        let addr = if self.e && (self.d & 0xFF) != 0 {
            let sum = self.d as u32 + off + idx + extra;
            (sum & 0xFFFF00) | (sum & 0xFF)
        } else {
            self.dp_addr(off, idx + extra)
        };
        bus.read(addr & 0xFFFF)
    }

    #[inline]
    fn read_dp16<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32) -> u16 {
        let lo = self.read_dp(bus, off, 0) as u16;
        let hi = self.read_dp(bus, off, 1) as u16;
        lo | (hi << 8)
    }

    /// Effective address in the data bank: the 16-bit sum's carry goes into
    /// the bank byte (absolute indexed and indirect indexed reads do this).
    #[inline]
    fn bank_addr(&self, base: u16, idx: u16) -> u32 {
        (((self.dbr as u32) << 16) + base as u32 + idx as u32) & 0xFF_FFFF
    }

    #[inline]
    fn read_bank<B: Bus + ?Sized>(&mut self, bus: &mut B, addr: u32) -> u8 {
        let bank = ((self.dbr as u32) << 16) + (addr & 0xFFFF);
        bus.read(bank)
    }

    #[inline]
    fn write_bank<B: Bus + ?Sized>(&mut self, bus: &mut B, addr: u32, v: u8) {
        bus.write(((self.dbr as u32) << 16) + (addr & 0xFFFF), v);
    }

    #[inline]
    fn read_stack<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32) -> u8 {
        bus.read(self.s.wrapping_add(off as u16) as u32)
    }

    #[inline]
    fn write_stack<B: Bus + ?Sized>(&mut self, bus: &mut B, off: u32, v: u8) {
        bus.write(self.s.wrapping_add(off as u16) as u32, v);
    }

    #[inline]
    fn idle2<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        if self.d & 0xFF != 0 {
            bus.idle();
        }
    }

    /// The index correction cycle: an internal cycle on a 16-bit index or
    /// when the index carries into the next page.
    #[inline]
    fn idle4<B: Bus + ?Sized>(&mut self, bus: &mut B, from: u16, to: u16) {
        if !self.x8() || (from >> 8) != (to >> 8) {
            bus.idle();
        }
    }

    #[inline]
    fn idle6<B: Bus + ?Sized>(&mut self, bus: &mut B, target: u16) {
        if self.e && (self.pc >> 8) != (target >> 8) {
            bus.idle();
        }
    }

    #[inline]
    fn index_for(&self, idx: u8) -> u16 {
        match idx {
            1 => self.x_val(),
            2 => self.y_val(),
            _ => 0,
        }
    }

    // --- interrupts -------------------------------------------------------

    /// Hardware interrupt entry (NMI, IRQ, reset).
    fn interrupt<B: Bus + ?Sized>(&mut self, bus: &mut B, vector: u16) {
        // The opcode fetch still happens but is discarded: PC stays on the
        // interrupted instruction, which is where RTI must return.
        bus.read(((self.pbr as u32) << 16) | self.pc as u32);
        bus.idle();
        if self.e {
            self.push(bus, (self.pc >> 8) as u8);
            self.push(bus, self.pc as u8);
            // Bit 4 is B here: clear, to tell an interrupt from a BRK.
            self.push(bus, self.p & !0x10 | 0x20);
        } else {
            self.push(bus, self.pbr);
            self.push(bus, (self.pc >> 8) as u8);
            self.push(bus, self.pc as u8);
            // There is no B flag in native mode: bit 4 is the index width, and
            // the interrupted code needs it back.
            self.push(bus, self.p);
        }
        self.p |= IRQ_DISABLE;
        self.p &= !DECIMAL;
        self.pbr = 0;
        let lo = bus.read(vector as u32) as u16;
        let hi = bus.read(vector as u32 + 1) as u16;
        self.pc = lo | (hi << 8);
    }

    pub fn trigger_nmi(&mut self) {
        self.nmi_pending = true;
    }

    pub fn set_irq(&mut self, line: bool) {
        if line && !self.irq_line {
            self.irq_pending = true;
        }
        self.irq_line = line;
    }

    /// True while WAI or STP holds the CPU and no interrupt is there to end
    /// it: every `step` is then one idle cycle that changes nothing. An IRQ
    /// ends WAI even with the I flag set.
    #[inline]
    pub fn halted(&self) -> bool {
        !self.reset_pending
            && if self.wai {
                !self.nmi_pending && !self.irq_line
            } else {
                self.stp
            }
    }

    /// Run one instruction, or take a pending interrupt. The bus counts the
    /// CPU cycles (one per read, write or idle).
    pub fn step<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        self.in_interrupt = false;
        if self.reset_pending {
            self.reset_sequence(bus);
        }
        // WAI/STP hold the CPU until an interrupt arrives.
        self.normalize_e();
        if self.wai {
            bus.idle();
            if self.nmi_pending {
                bus.idle();
                self.wai = false;
                self.take_nmi(bus);
            } else if self.irq_line {
                bus.idle();
                self.wai = false;
                self.irq_pending = false;
                // With the I flag set the program just goes on after WAI.
                if self.p & IRQ_DISABLE == 0 {
                    self.take_irq(bus);
                }
            }
            return;
        }
        if self.stp {
            bus.idle();
            return;
        }
        if self.nmi_pending {
            self.take_nmi(bus);
            return;
        }
        if self.irq_line && self.p & IRQ_DISABLE == 0 {
            self.irq_pending = false;
            self.take_irq(bus);
            return;
        }
        self.irq_pending = false;

        self.normalize_e();
        let op = self.fetch(bus);
        Ops::<B>::TABLE[op as usize](self, bus);
    }

    /// One opcode's handler. The decode entry is a constant here, so the
    /// compiler reduces [`Cpu::execute`] to just this opcode's code.
    fn run_op<B: Bus + ?Sized, const OP: usize>(&mut self, bus: &mut B) {
        let entry = const { DECODE[OP] };
        let is8 = match entry.width {
            1 => self.m8(),
            2 => self.x8(),
            _ => true,
        };
        self.execute(bus, OP as u8, entry, is8);
    }

    /// In emulation mode the stack pointer's high byte is always 01.
    fn normalize_e(&mut self) {
        if self.e {
            self.s = (self.s & 0x00FF) | 0x0100;
            self.x &= 0xFF;
            self.y &= 0xFF;
            self.p |= MEM_8 | INDEX_8;
        }
    }

    fn take_nmi<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        self.nmi_pending = false;
        self.in_interrupt = true;
        let v = if self.e { VECTOR_NMI_E } else { VECTOR_NMI };
        self.interrupt(bus, v);
    }

    fn take_irq<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        self.in_interrupt = true;
        let v = if self.e { VECTOR_IRQ_E } else { VECTOR_IRQ };
        self.interrupt(bus, v);
    }

    // --- execution ---------------------------------------------------------

    #[inline(always)]
    fn execute<B: Bus + ?Sized>(&mut self, bus: &mut B, op: u8, e: Entry, is8: bool) {
        let width8 = is8;
        match e.kind {
            K_IMMEDIATE_READ => {
                let v = if width8 {
                    self.fetch(bus) as u16
                } else {
                    self.fetch16(bus)
                };
                self.alu(e.alu, v, width8);
            }
            K_BIT_IMMEDIATE => {
                let v = if width8 {
                    self.fetch(bus) as u16
                } else {
                    self.fetch16(bus)
                };
                let a = if width8 { self.a8() as u16 } else { self.c };
                self.set_flag(ZERO, (a & v) == 0);
            }
            K_BANK_READ => {
                let base = self.fetch16(bus);
                let idx = self.index_for(e.arg);
                let sum = base.wrapping_add(idx);
                if e.arg != 0 {
                    self.idle4(bus, base, sum);
                }
                let addr = self.bank_addr(base, idx);
                let v = if width8 {
                    bus.read(addr) as u16
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_LONG_READ => {
                let base = self.fetch16(bus);
                let bank = self.fetch(bus) as u32;
                let idx = self.index_for(e.arg);
                let addr = (bank << 16) + base as u32 + idx as u32;
                let v = if width8 {
                    bus.read(addr) as u16
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_DIRECT_READ => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let idx = self.index_for(e.arg) as u32;
                if e.arg != 0 {
                    bus.idle();
                }
                if width8 {
                    let v = self.read_dp(bus, off, idx) as u16;
                    self.alu(e.alu, v, true);
                } else {
                    let lo = self.read_dp(bus, off, idx) as u16;
                    let hi = self.read_dp(bus, off, idx + 1) as u16;
                    self.alu(e.alu, lo | (hi << 8), false);
                }
            }
            K_INDIRECT_READ => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let ptr = self.read_dp16(bus, off);
                let v = if width8 {
                    self.read_bank(bus, ptr as u32) as u16
                } else {
                    let lo = self.read_bank(bus, ptr as u32) as u16;
                    let hi = self.read_bank(bus, ptr.wrapping_add(1) as u32) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_INDEXED_INDIRECT_READ => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                bus.idle();
                let idx = self.x_val() as u32;
                let lo = self.read_dpx(bus, off, idx, 0) as u16;
                let hi = self.read_dpx(bus, off, idx, 1) as u16;
                let ptr = lo | (hi << 8);
                let v = if width8 {
                    self.read_bank(bus, ptr as u32) as u16
                } else {
                    let lo = self.read_bank(bus, ptr as u32) as u16;
                    let hi = self.read_bank(bus, ptr.wrapping_add(1) as u32) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_INDIRECT_INDEXED_READ => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let ptr = self.read_dp16(bus, off);
                let sum = ptr.wrapping_add(self.y_val());
                self.idle4(bus, ptr, sum);
                let addr = self.bank_addr(ptr, self.y_val());
                let v = if width8 {
                    bus.read(addr) as u16
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_INDIRECT_LONG_READ => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let lo = self.read_dp(bus, off, 0) as u32;
                let hi = self.read_dp(bus, off, 1) as u32;
                let bank = self.read_dp(bus, off, 2) as u32;
                let ptr = (lo | (hi << 8)) as u16;
                let full = (bank << 16) + ptr as u32 + self.index_for(e.arg) as u32;
                let v = if width8 {
                    bus.read(full) as u16
                } else {
                    let lo = bus.read(full) as u16;
                    let hi = bus.read(full.wrapping_add(1)) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_STACK_READ => {
                let off = self.fetch(bus) as u32;
                bus.idle();
                let v = if width8 {
                    self.read_stack(bus, off) as u16
                } else {
                    let lo = self.read_stack(bus, off) as u16;
                    let hi = self.read_stack(bus, off + 1) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_INDIRECT_STACK_READ => {
                let off = self.fetch(bus) as u32;
                bus.idle();
                let lo = self.read_stack(bus, off) as u16;
                let hi = self.read_stack(bus, off + 1) as u16;
                let ptr = lo | (hi << 8);
                bus.idle();
                let addr = self.bank_addr(ptr, self.y_val());
                let v = if width8 {
                    bus.read(addr) as u16
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    lo | (hi << 8)
                };
                self.alu(e.alu, v, width8);
            }
            K_DIRECT_WRITE => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let idx_reg = e.arg >> 2;
                if idx_reg != 0 {
                    bus.idle();
                }
                let idx = self.index_for(idx_reg) as u32;
                let reg = e.arg & 3;
                let v = self.store_reg(reg, width8);
                if width8 {
                    self.write_dp(bus, off, idx, v as u8);
                } else {
                    self.write_dp(bus, off, idx, v as u8);
                    self.write_dp(bus, off, idx + 1, (v >> 8) as u8);
                }
            }
            K_BANK_WRITE => {
                let base = self.fetch16(bus);
                let idx_reg = e.arg >> 2;
                if idx_reg != 0 {
                    bus.idle();
                }
                let addr = self.bank_addr(base, self.index_for(idx_reg));
                let reg = e.arg & 3;
                let v = self.store_reg(reg, width8);
                if width8 {
                    bus.write(addr, v as u8);
                } else {
                    bus.write(addr, v as u8);
                    bus.write(addr.wrapping_add(1), (v >> 8) as u8);
                }
            }
            K_LONG_WRITE => {
                let base = self.fetch16(bus);
                let bank = self.fetch(bus) as u32;
                let idx = self.index_for(e.arg >> 2);
                let addr = (bank << 16) + base as u32 + idx as u32;
                let v = self.store_reg(0, width8);
                if width8 {
                    bus.write(addr, v as u8);
                } else {
                    bus.write(addr, v as u8);
                    bus.write(addr.wrapping_add(1), (v >> 8) as u8);
                }
            }
            K_INDIRECT_WRITE => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let ptr = self.read_dp16(bus, off);
                let v = self.store_reg(0, width8);
                if width8 {
                    self.write_bank(bus, ptr as u32, v as u8);
                } else {
                    self.write_bank(bus, ptr as u32, v as u8);
                    self.write_bank(bus, ptr.wrapping_add(1) as u32, (v >> 8) as u8);
                }
            }
            K_INDEXED_INDIRECT_WRITE => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                bus.idle();
                let idx = self.x_val() as u32;
                let lo = self.read_dpx(bus, off, idx, 0) as u16;
                let hi = self.read_dpx(bus, off, idx, 1) as u16;
                let ptr = lo | (hi << 8);
                let v = self.store_reg(0, width8);
                if width8 {
                    self.write_bank(bus, ptr as u32, v as u8);
                } else {
                    self.write_bank(bus, ptr as u32, v as u8);
                    self.write_bank(bus, ptr.wrapping_add(1) as u32, (v >> 8) as u8);
                }
            }
            K_INDIRECT_INDEXED_WRITE => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let ptr = self.read_dp16(bus, off);
                bus.idle();
                let addr = self.bank_addr(ptr, self.y_val());
                let v = self.store_reg(0, width8);
                if width8 {
                    bus.write(addr, v as u8);
                } else {
                    bus.write(addr, v as u8);
                    bus.write(addr.wrapping_add(1), (v >> 8) as u8);
                }
            }
            K_INDIRECT_LONG_WRITE => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let lo = self.read_dp(bus, off, 0) as u32;
                let hi = self.read_dp(bus, off, 1) as u32;
                let bank = self.read_dp(bus, off, 2) as u32;
                let ptr = (lo | (hi << 8)) as u16;
                let addr = (bank << 16) + ptr as u32 + self.index_for(e.arg >> 2) as u32;
                let v = self.store_reg(0, width8);
                if width8 {
                    bus.write(addr, v as u8);
                } else {
                    bus.write(addr, v as u8);
                    bus.write(addr.wrapping_add(1), (v >> 8) as u8);
                }
            }
            K_STACK_WRITE => {
                let off = self.fetch(bus) as u32;
                bus.idle();
                let v = self.store_reg(0, width8);
                if width8 {
                    self.write_stack(bus, off, v as u8);
                } else {
                    self.write_stack(bus, off, v as u8);
                    self.write_stack(bus, off + 1, (v >> 8) as u8);
                }
            }
            K_INDIRECT_STACK_WRITE => {
                let off = self.fetch(bus) as u32;
                bus.idle();
                let lo = self.read_stack(bus, off) as u16;
                let hi = self.read_stack(bus, off + 1) as u16;
                let ptr = lo | (hi << 8);
                bus.idle();
                let addr = self.bank_addr(ptr, self.y_val());
                let v = self.store_reg(0, width8);
                if width8 {
                    bus.write(addr, v as u8);
                } else {
                    bus.write(addr, v as u8);
                    bus.write(addr.wrapping_add(1), (v >> 8) as u8);
                }
            }
            K_DIRECT_MODIFY => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                if width8 {
                    let v = self.read_dp(bus, off, 0);
                    if self.e { self.write_dp(bus, off, 0, v); } else { bus.idle(); }
                    let r = self.alu(e.alu, v as u16, true);
                    self.write_dp(bus, off, 0, r as u8);
                } else {
                    let lo = self.read_dp(bus, off, 0) as u16;
                    let hi = self.read_dp(bus, off, 1) as u16;
                    bus.idle();
                    let r = self.alu(e.alu, lo | (hi << 8), false);
                    self.write_dp(bus, off, 1, (r >> 8) as u8);
                    self.write_dp(bus, off, 0, r as u8);
                }
            }
            K_DIRECT_INDEXED_MODIFY => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                bus.idle();
                let idx = self.x_val() as u32;
                if width8 {
                    let v = self.read_dp(bus, off, idx);
                    if self.e { self.write_dp(bus, off, idx, v); } else { bus.idle(); }
                    let r = self.alu(e.alu, v as u16, true);
                    self.write_dp(bus, off, idx, r as u8);
                } else {
                    let lo = self.read_dp(bus, off, idx) as u16;
                    let hi = self.read_dp(bus, off, idx + 1) as u16;
                    bus.idle();
                    let r = self.alu(e.alu, lo | (hi << 8), false);
                    self.write_dp(bus, off, idx + 1, (r >> 8) as u8);
                    self.write_dp(bus, off, idx, r as u8);
                }
            }
            K_BANK_MODIFY => {
                let base = self.fetch16(bus);
                let addr = ((self.dbr as u32) << 16) + base as u32;
                if width8 {
                    let v = bus.read(addr);
                    if self.e { bus.write(addr, v); } else { bus.idle(); }
                    let r = self.alu(e.alu, v as u16, true);
                    bus.write(addr, r as u8);
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    bus.idle();
                    let r = self.alu(e.alu, lo | (hi << 8), false);
                    bus.write(addr.wrapping_add(1), (r >> 8) as u8);
                    bus.write(addr, r as u8);
                }
            }
            K_BANK_INDEXED_MODIFY => {
                let base = self.fetch16(bus);
                bus.idle();
                let idx = self.x_val();
                let addr = self.bank_addr(base, idx);
                if width8 {
                    let v = bus.read(addr);
                    if self.e { bus.write(addr, v); } else { bus.idle(); }
                    let r = self.alu(e.alu, v as u16, true);
                    bus.write(addr, r as u8);
                } else {
                    let lo = bus.read(addr) as u16;
                    let hi = bus.read(addr.wrapping_add(1)) as u16;
                    bus.idle();
                    let r = self.alu(e.alu, lo | (hi << 8), false);
                    bus.write(addr.wrapping_add(1), (r >> 8) as u8);
                    bus.write(addr, r as u8);
                }
            }
            K_IMPLIED_MODIFY => {
                bus.idle();
                if e.arg == 0 {
                    if width8 {
                        let r = self.alu(e.alu, self.a8() as u16, true);
                        self.set_a8(r as u8);
                    } else {
                        let r = self.alu(e.alu, self.c, false);
                        self.c = r;
                    }
                } else {
                    let use8 = e.width == 2 && is8;
                    if e.arg == 1 {
                        if use8 {
                            let r = self.alu(e.alu, self.x & 0xFF, true);
                            self.x = r & 0xFF;
                        } else {
                            let r = self.alu(e.alu, self.x, false);
                            self.x = r;
                        }
                    } else {
                        if use8 {
                            let r = self.alu(e.alu, self.y & 0xFF, true);
                            self.y = r & 0xFF;
                        } else {
                            let r = self.alu(e.alu, self.y, false);
                            self.y = r;
                        }
                    }
                }
            }
            K_BRANCH => {
                let rel = self.fetch(bus) as i8;
                let take = self.branch_cond(e.arg);
                if take {
                    let target = self.pc.wrapping_add(rel as u16);
                    self.idle6(bus, target);
                    bus.idle();
                    self.pc = target;
                }
            }
            K_BRANCH_LONG => {
                let rel = self.fetch16(bus) as i16;
                bus.idle();
                self.pc = self.pc.wrapping_add(rel as u16);
            }
            K_JUMP_SHORT => {
                self.pc = self.fetch16(bus);
            }
            K_JUMP_LONG => {
                let lo = self.fetch16(bus);
                self.pbr = self.fetch(bus);
                self.pc = lo;
            }
            K_JUMP_INDIRECT => {
                let ptr = self.fetch16(bus);
                let lo = bus.read(ptr as u32) as u16;
                let hi = bus.read(ptr.wrapping_add(1) as u32) as u16;
                self.pc = lo | (hi << 8);
            }
            K_JUMP_INDEXED_INDIRECT => {
                let base = self.fetch16(bus);
                bus.idle();
                let ptr = base.wrapping_add(self.x_val());
                let lo = bus.read((self.pbr as u32) << 16 | (ptr as u32 & 0xFFFF)) as u16;
                let hi = bus.read(
                    ((self.pbr as u32) << 16) | (ptr.wrapping_add(1) as u32 & 0xFFFF),
                ) as u16;
                self.pc = lo | (hi << 8);
            }
            K_JUMP_INDIRECT_LONG => {
                let ptr = self.fetch16(bus);
                let lo = bus.read(ptr as u32) as u16;
                let hi = bus.read(ptr.wrapping_add(1) as u32) as u16;
                self.pbr = bus.read(ptr.wrapping_add(2) as u32);
                self.pc = lo | (hi << 8);
            }
            K_CALL_SHORT => {
                let target = self.fetch16(bus);
                bus.idle();
                self.pc = self.pc.wrapping_sub(1);
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                self.pc = target;
            }
            K_CALL_LONG => {
                let target = self.fetch16(bus);
                self.push(bus, self.pbr);
                bus.idle();
                let bank = self.fetch(bus);
                self.pc = self.pc.wrapping_sub(1);
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                self.pbr = bank;
                self.pc = target;
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_CALL_INDEXED_INDIRECT => {
                let base = self.fetch(bus) as u16;
                self.push(bus, (self.pc >> 8) as u8);
                self.push(bus, self.pc as u8);
                let hi = self.fetch(bus) as u16;
                bus.idle();
                let ptr = (base | (hi << 8)).wrapping_add(self.x_val());
                let lo = bus.read(((self.pbr as u32) << 16) | (ptr as u32 & 0xFFFF)) as u16;
                let hi2 = bus.read(
                    ((self.pbr as u32) << 16) | (ptr.wrapping_add(1) as u32 & 0xFFFF),
                ) as u16;
                self.pc = lo | (hi2 << 8);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_RETURN_INTERRUPT => {
                bus.idle();
                bus.idle();
                let p = self.pull(bus);
                self.set_p_from_stack(p);
                if self.e {
                    let lo = self.pull(bus) as u16;
                    let hi = self.pull(bus) as u16;
                    self.pc = lo | (hi << 8);
                } else {
                    let lo = self.pull(bus) as u16;
                    let hi = self.pull(bus) as u16;
                    self.pc = lo | (hi << 8);
                    self.pbr = self.pull(bus);
                }
            }
            K_RETURN_SHORT => {
                bus.idle();
                bus.idle();
                let v = self.pull16(bus);
                bus.idle();
                self.pc = v.wrapping_add(1);
            }
            K_RETURN_LONG => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                let bank = self.pull(bus);
                self.pc = (lo | (hi << 8)).wrapping_add(1);
                self.pbr = bank;
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_PUSH => {
                bus.idle();
                let arg = e.arg;
                if e.width == 1 {
                    if width8 {
                        self.push(bus, self.a8());
                    } else {
                        self.push(bus, (self.c >> 8) as u8);
                        self.push(bus, self.a8());
                    }
                } else if is8 {
                    let v = if arg == 1 { self.x } else { self.y } as u8;
                    self.push(bus, v);
                } else {
                    let v = if arg == 1 { self.x } else { self.y };
                    self.push(bus, (v >> 8) as u8);
                    self.push(bus, v as u8);
                }
            }
            K_PUSH8 => {
                bus.idle();
                let v = match e.arg {
                    0 => self.p,
                    1 => self.pbr,
                    _ => self.dbr,
                };
                self.push(bus, v);
            }
            K_PUSH_D => {
                bus.idle();
                self.push(bus, (self.d >> 8) as u8);
                self.push(bus, self.d as u8);
            }
            K_PULL => {
                bus.idle();
                bus.idle();
                if e.width == 1 {
                    if width8 {
                        let v = self.pull(bus);
                        self.set_a8(v);
                        self.set_nz8(v);
                    } else {
                        let lo = self.pull(bus) as u16;
                        let hi = self.pull(bus) as u16;
                        let v = lo | (hi << 8);
                        self.c = v;
                        self.set_nz16(v);
                    }
                } else if is8 {
                    let v = self.pull(bus);
                    if e.arg == 1 {
                        self.x = v as u16;
                    } else {
                        self.y = v as u16;
                    }
                    self.set_nz8(v);
                } else {
                    let lo = self.pull(bus) as u16;
                    let hi = self.pull(bus) as u16;
                    let v = lo | (hi << 8);
                    if e.arg == 1 {
                        self.x = v;
                    } else {
                        self.y = v;
                    }
                    self.set_nz16(v);
                }
            }
            K_PULL_P => {
                bus.idle();
                bus.idle();
                let v = self.pull(bus);
                self.set_p_from_stack(v);
            }
            K_PULL_D => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                self.d = lo | (hi << 8);
                let v = self.d;
                self.set_nz16(v);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_PULL_B => {
                bus.idle();
                bus.idle();
                let v = self.pull(bus);
                self.dbr = v;
                self.set_nz8(v);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_PUSH_EFFECTIVE_ADDRESS => {
                let v = self.fetch16(bus);
                self.push(bus, (v >> 8) as u8);
                self.push(bus, v as u8);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_PUSH_EFFECTIVE_INDIRECT_ADDRESS => {
                let off = self.fetch(bus) as u32;
                self.idle2(bus);
                let v = self.read_dp16(bus, off);
                self.push(bus, (v >> 8) as u8);
                self.push(bus, v as u8);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_PUSH_EFFECTIVE_RELATIVE_ADDRESS => {
                let rel = self.fetch16(bus) as i16;
                bus.idle();
                let v = self.pc.wrapping_add(rel as u16);
                self.push(bus, (v >> 8) as u8);
                self.push(bus, v as u8);
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_TRANSFER => {
                bus.idle();
                match e.arg {
                    0 => {
                        // TXA/TYA: the source's 16-bit value goes to A when M=0;
                        // with M=1 only the low byte, the high byte is cleared.
                        if width8 {
                            let v = self.x as u8;
                            self.set_a8(v);
                            self.set_nz8(v);
                        } else {
                            let v = self.x_val();
                            self.c = v;
                            self.set_nz16(v);
                        }
                    }
                    1 => {
                        if width8 {
                            let v = self.y as u8;
                            self.set_a8(v);
                            self.set_nz8(v);
                        } else {
                            let v = self.y_val();
                            self.c = v;
                            self.set_nz16(v);
                        }
                    }
                    2 => {
                        if width8 {
                            let v = self.a8();
                            self.set_x(v as u16);
                            self.set_nz8(v);
                        } else {
                            let v = self.c;
                            self.set_x(v);
                            self.set_nz16(v);
                        }
                    }
                    3 => {
                        if width8 {
                            let v = self.a8();
                            self.set_y(v as u16);
                            self.set_nz8(v);
                        } else {
                            let v = self.c;
                            self.set_y(v);
                            self.set_nz16(v);
                        }
                    }
                    4 => {
                        let v = self.x_val();
                        self.set_y(v);
                        if width8 {
                            self.set_nz8(v as u8);
                        } else {
                            self.set_nz16(v);
                        }
                    }
                    _ => {
                        let v = self.y_val();
                        self.set_x(v);
                        if width8 {
                            self.set_nz8(v as u8);
                        } else {
                            self.set_nz16(v);
                        }
                    }
                }
            }
            K_TRANSFER16 => {
                bus.idle();
                match e.arg {
                    0 => {
                        self.c = self.s;
                        let v = self.c;
                        self.set_nz16(v);
                    }
                    1 => {
                        self.d = self.c;
                        let v = self.d;
                        self.set_nz16(v);
                    }
                    _ => {
                        self.c = self.d;
                        let v = self.c;
                        self.set_nz16(v);
                    }
                }
            }
            K_TRANSFER_CS => {
                bus.idle();
                self.s = self.c;
                if self.e {
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_TRANSFER_SX => {
                bus.idle();
                if is8 {
                    let v = self.s as u8;
                    self.set_x(v as u16);
                    self.set_nz8(v);
                } else {
                    let v = self.s;
                    self.set_x(v);
                    self.set_nz16(v);
                }
            }
            K_TRANSFER_XS => {
                bus.idle();
                if self.e {
                    self.s = (self.s & 0xFF00) | (self.x & 0xFF);
                } else {
                    self.s = self.x_val();
                }
            }
            K_SET_FLAG => {
                bus.idle();
                let bit = match e.arg {
                    0 => CARRY,
                    1 => IRQ_DISABLE,
                    2 => DECIMAL,
                    _ => OVERFLOW,
                };
                self.p |= bit;
            }
            K_CLEAR_FLAG => {
                bus.idle();
                let bit = match e.arg {
                    0 => CARRY,
                    1 => IRQ_DISABLE,
                    2 => DECIMAL,
                    _ => OVERFLOW,
                };
                self.p &= !bit;
            }
            K_SET_P => {
                let v = self.fetch(bus);
                bus.idle();
                self.p |= v;
                if self.e {
                    self.p |= MEM_8 | INDEX_8;
                }
                if self.x8() {
                    self.x &= 0xFF;
                    self.y &= 0xFF;
                }
            }
            K_RESET_P => {
                let v = self.fetch(bus);
                bus.idle();
                self.p &= !v;
                if self.e {
                    self.p |= MEM_8 | INDEX_8;
                }
                if self.x8() {
                    self.x &= 0xFF;
                    self.y &= 0xFF;
                }
            }
            K_EXCHANGE_CE => {
                bus.idle();
                let c = self.flag(CARRY);
                let e = self.e;
                self.set_flag(CARRY, e);
                self.e = c;
                if self.e {
                    self.p |= MEM_8 | INDEX_8;
                    self.x &= 0xFF;
                    self.y &= 0xFF;
                    self.s = (self.s & 0x00FF) | 0x0100;
                }
            }
            K_EXCHANGE_BA => {
                bus.idle();
                bus.idle();
                self.c = self.c.rotate_left(8);
                let v = self.a8();
                self.set_nz8(v);
            }
            K_NO_OPERATION => {
                bus.idle();
            }
            K_PREFIX => {
                bus.idle();
                self.pc = self.pc.wrapping_add(1);
            }
            K_STOP => {
                busy(bus);
                self.stp = true;
            }
            K_WAIT => {
                busy(bus);
                self.wai = true;
            }
            K_INTERRUPT => {
                // BRK ($00) and COP ($02): one parameter byte, then the
                // interrupt sequence with the opcode-specific vector.
                self.fetch(bus);
                let saved_p = self.p;
                let vec = match (op, self.e) {
                    (0x00, true) => VECTOR_BRK_E,
                    (0x00, false) => VECTOR_BRK,
                    (0x02, true) => VECTOR_COP_E,
                    _ => VECTOR_COP,
                };
                if self.e {
                    self.push(bus, (self.pc >> 8) as u8);
                    self.push(bus, self.pc as u8);
                    self.push(bus, saved_p | 0x30);
                } else {
                    self.push(bus, self.pbr);
                    self.push(bus, (self.pc >> 8) as u8);
                    self.push(bus, self.pc as u8);
                    self.push(bus, saved_p);
                }
                self.p |= IRQ_DISABLE;
                self.p &= !DECIMAL;
                self.pbr = 0;
                let lo = bus.read(vec as u32) as u16;
                let hi = bus.read(vec as u32 + 1) as u16;
                self.pc = lo | (hi << 8);
            }
            K_BLOCK_MOVE => {
                // PC now points just past the opcode; fetch the two bank bytes.
                let dest = self.fetch(bus);
                let src = self.fetch(bus);
                let adjust: i32 = if e.arg == 0 { -1 } else { 1 };
                self.dbr = dest;
                loop {
                    let src_addr = ((src as u32) << 16) | self.x_val() as u32;
                    let dst_addr = ((dest as u32) << 16) | self.y_val() as u32;
                    let v = bus.read(src_addr);
                    bus.write(dst_addr, v);
                    bus.idle();
                    if self.x8() {
                        self.x = (self.x & 0xFF00)
                            | (((self.x as i32 + adjust) & 0xFF) as u16);
                        self.y = (self.y & 0xFF00)
                            | (((self.y as i32 + adjust) & 0xFF) as u16);
                    } else {
                        self.x = self.x.wrapping_add(adjust as u16);
                        self.y = self.y.wrapping_add(adjust as u16);
                    }
                    bus.idle();
                    self.c = self.c.wrapping_sub(1);
                    if self.c == 0xFFFF {
                        break;
                    }
                    // The CPU rewinds and re-executes the instruction: three
                    // refetch cycles, without changing where PC ends up.
                    self.pc = self.pc.wrapping_sub(3);
                    let _ = self.fetch(bus);
                    let _ = self.fetch(bus);
                    let _ = self.fetch(bus);
                }
            }
            _ => {}
        }
    }

    fn store_reg(&self, reg: u8, is8: bool) -> u16 {
        match reg {
            0 => {
                if is8 {
                    self.a8() as u16
                } else {
                    self.c
                }
            }
            1 => {
                if is8 {
                    self.x_val() & 0xFF
                } else {
                    self.x_val()
                }
            }
            2 => {
                if is8 {
                    self.y_val() & 0xFF
                } else {
                    self.y_val()
                }
            }
            _ => 0,
        }
    }

    fn branch_cond(&self, cond: u8) -> bool {
        match cond {
            0 => !self.flag(NEGATIVE),
            1 => self.flag(NEGATIVE),
            2 => !self.flag(OVERFLOW),
            3 => self.flag(OVERFLOW),
            4 => true,
            5 => !self.flag(CARRY),
            6 => self.flag(CARRY),
            7 => !self.flag(ZERO),
            _ => self.flag(ZERO),
        }
    }

    fn set_p_from_stack(&mut self, v: u8) {
        if self.e {
            self.p = (v & 0xCF) | MEM_8 | INDEX_8;
            self.x &= 0xFF;
            self.y &= 0xFF;
        } else {
            self.p = v;
            if self.x8() {
                self.x &= 0xFF;
                self.y &= 0xFF;
            }
        }
    }

    /// Apply an ALU operation, returning the result (used by the store forms
    /// of RMW instructions).
    fn alu(&mut self, op: u8, val: u16, is8: bool) -> u16 {
        if is8 {
            let m = val as u8;
            match op {
                A_ORA => {
                    let r = self.a8() | m;
                    self.set_a8(r);
                    self.set_nz8(r);
                    r as u16
                }
                A_AND => {
                    let r = self.a8() & m;
                    self.set_a8(r);
                    self.set_nz8(r);
                    r as u16
                }
                A_EOR => {
                    let r = self.a8() ^ m;
                    self.set_a8(r);
                    self.set_nz8(r);
                    r as u16
                }
                A_ADC => self.adc8(m),
                A_LDA => {
                    self.set_a8(m);
                    self.set_nz8(m);
                    m as u16
                }
                A_CMP => self.cmp8(self.a8(), m) as u16,
                A_SBC => self.sbc8(m),
                A_LDY => {
                    self.y = m as u16;
                    self.set_nz8(m);
                    m as u16
                }
                A_LDX => {
                    self.x = m as u16;
                    self.set_nz8(m);
                    m as u16
                }
                A_CPY => self.cmp8(self.y as u8, m) as u16,
                A_CPX => self.cmp8(self.x as u8, m) as u16,
                A_BIT => {
                    self.set_flag(ZERO, (m & self.a8()) == 0);
                    self.set_flag(OVERFLOW, m & 0x40 != 0);
                    self.set_flag(NEGATIVE, m & 0x80 != 0);
                    m as u16
                }
                A_ASL => {
                    let c = m & 0x80 != 0;
                    let r = m << 1;
                    self.set_flag(CARRY, c);
                    self.set_nz8(r);
                    r as u16
                }
                A_ROL => {
                    let c = m & 0x80 != 0;
                    let r = (m << 1) | self.flag(CARRY) as u8;
                    self.set_flag(CARRY, c);
                    self.set_nz8(r);
                    r as u16
                }
                A_LSR => {
                    let c = m & 1 != 0;
                    let r = m >> 1;
                    self.set_flag(CARRY, c);
                    self.set_nz8(r);
                    r as u16
                }
                A_ROR => {
                    let c = m & 1 != 0;
                    let r = (m >> 1) | if self.flag(CARRY) { 0x80 } else { 0 };
                    self.set_flag(CARRY, c);
                    self.set_nz8(r);
                    r as u16
                }
                A_DEC => {
                    let r = m.wrapping_sub(1);
                    self.set_nz8(r);
                    r as u16
                }
                A_INC => {
                    let r = m.wrapping_add(1);
                    self.set_nz8(r);
                    r as u16
                }
                A_TSB => {
                    self.set_flag(ZERO, (m & self.a8()) == 0);
                    (m | self.a8()) as u16
                }
                A_TRB => {
                    self.set_flag(ZERO, (m & self.a8()) == 0);
                    (m & !self.a8()) as u16
                }
                _ => 0,
            }
        } else {
            let m = val;
            match op {
                A_ORA => {
                    let r = self.c | m;
                    self.c = r;
                    self.set_nz16(r);
                    r
                }
                A_AND => {
                    let r = self.c & m;
                    self.c = r;
                    self.set_nz16(r);
                    r
                }
                A_EOR => {
                    let r = self.c ^ m;
                    self.c = r;
                    self.set_nz16(r);
                    r
                }
                A_ADC => self.adc16(m),
                A_LDA => {
                    self.c = m;
                    self.set_nz16(m);
                    m
                }
                A_CMP => self.cmp16(self.c, m),
                A_SBC => self.sbc16(m),
                A_LDY => {
                    self.y = m;
                    self.set_nz16(m);
                    m
                }
                A_LDX => {
                    self.x = m;
                    self.set_nz16(m);
                    m
                }
                A_CPY => self.cmp16(self.y, m),
                A_CPX => self.cmp16(self.x, m),
                A_BIT => {
                    self.set_flag(ZERO, (m & self.c) == 0);
                    self.set_flag(OVERFLOW, m & 0x4000 != 0);
                    self.set_flag(NEGATIVE, m & 0x8000 != 0);
                    m
                }
                A_ASL => {
                    let c = m & 0x8000 != 0;
                    let r = m << 1;
                    self.set_flag(CARRY, c);
                    self.set_nz16(r);
                    r
                }
                A_ROL => {
                    let c = m & 0x8000 != 0;
                    let r = (m << 1) | self.flag(CARRY) as u16;
                    self.set_flag(CARRY, c);
                    self.set_nz16(r);
                    r
                }
                A_LSR => {
                    let c = m & 1 != 0;
                    let r = m >> 1;
                    self.set_flag(CARRY, c);
                    self.set_nz16(r);
                    r
                }
                A_ROR => {
                    let c = m & 1 != 0;
                    let r = (m >> 1) | if self.flag(CARRY) { 0x8000 } else { 0 };
                    self.set_flag(CARRY, c);
                    self.set_nz16(r);
                    r
                }
                A_DEC => {
                    let r = m.wrapping_sub(1);
                    self.set_nz16(r);
                    r
                }
                A_INC => {
                    let r = m.wrapping_add(1);
                    self.set_nz16(r);
                    r
                }
                A_TSB => {
                    self.set_flag(ZERO, (m & self.c) == 0);
                    m | self.c
                }
                A_TRB => {
                    self.set_flag(ZERO, (m & self.c) == 0);
                    m & !self.c
                }
                _ => 0,
            }
        }
    }

    fn adc8(&mut self, m: u8) -> u16 {
        let a = self.a8();
        let carry = self.flag(CARRY) as u16;
        if !self.flag(DECIMAL) {
            let sum = a as u16 + m as u16 + carry;
            let r = sum as u8;
            self.set_flag(CARRY, sum > 0xFF);
            self.set_flag(OVERFLOW, (!(a ^ m) & (a ^ r) & 0x80) != 0);
            self.set_a8(r);
            self.set_nz8(r);
            r as u16
        } else {
            let mut lo = (a & 0x0F) as u16 + (m & 0x0F) as u16 + carry;
            if lo > 0x09 {
                lo += 0x06;
            }
            let carry1 = lo > 0x0F;
            let mut hi = (a & 0xF0) as u16 + (m & 0xF0) as u16 + ((carry1 as u16) << 4) + (lo & 0x0F);
            self.set_flag(OVERFLOW, (!(a ^ m) & (a ^ (hi as u8)) & 0x80) != 0);
            if hi > 0x9F {
                hi += 0x60;
            }
            let r = hi as u8;
            self.set_flag(CARRY, hi > 0xFF);
            self.set_a8(r);
            self.set_nz8(r);
            r as u16
        }
    }

    fn adc16(&mut self, m: u16) -> u16 {
        let a = self.c;
        let carry = self.flag(CARRY) as u32;
        if !self.flag(DECIMAL) {
            let sum = a as u32 + m as u32 + carry;
            let r = sum as u16;
            self.set_flag(CARRY, sum > 0xFFFF);
            self.set_flag(OVERFLOW, (!(a ^ m) & (a ^ r) & 0x8000) != 0);
            self.c = r;
            self.set_nz16(r);
            r
        } else {
            let mut r = (a & 0x000F) as u32 + (m & 0x000F) as u32 + carry;
            if r > 0x0009 {
                r += 0x0006;
            }
            let mut c = r > 0x000F;
            let mut v = (a & 0x00F0) as u32 + (m & 0x00F0) as u32 + ((c as u32) << 4) + (r & 0x000F);
            if v > 0x009F {
                v += 0x0060;
            }
            c = v > 0x00FF;
            let mut w = (a & 0x0F00) as u32 + (m & 0x0F00) as u32 + ((c as u32) << 8) + (v & 0x00FF);
            if w > 0x09FF {
                w += 0x0600;
            }
            c = w > 0x0FFF;
            let mut x = (a & 0xF000) as u32 + (m & 0xF000) as u32 + ((c as u32) << 12) + (w & 0x0FFF);
            let res = x as u16;
            self.set_flag(OVERFLOW, (!(a ^ m) & (a ^ res) & 0x8000) != 0);
            if x > 0x9FFF {
                x += 0x6000;
            }
            let r16 = x as u16;
            self.set_flag(CARRY, x > 0xFFFF);
            self.c = r16;
            self.set_nz16(r16);
            r16
        }
    }

    fn sbc8(&mut self, m: u8) -> u16 {
        let a = self.a8();
        let inv = !m;
        let carry = self.flag(CARRY) as u16;
        if !self.flag(DECIMAL) {
            let sum = a as u16 + inv as u16 + carry;
            let r = sum as u8;
            self.set_flag(CARRY, sum > 0xFF);
            self.set_flag(OVERFLOW, (!(a ^ inv) & (a ^ r) & 0x80) != 0);
            self.set_a8(r);
            self.set_nz8(r);
            r as u16
        } else {
            let mut lo = (a & 0x0F) as i32 + (inv & 0x0F) as i32 + carry as i32;
            if lo <= 0x0F {
                lo -= 0x06;
            }
            let c1 = lo > 0x0F;
            let mut hi = (a & 0xF0) as i32 + (inv & 0xF0) as i32 + ((c1 as i32) << 4) + (lo & 0x0F);
            self.set_flag(OVERFLOW, (!(a ^ inv) & (a ^ (hi as u8)) & 0x80) != 0);
            if hi <= 0xFF {
                hi -= 0x60;
            }
            let r = hi as u8;
            self.set_flag(CARRY, hi > 0xFF);
            self.set_a8(r);
            self.set_nz8(r);
            r as u16
        }
    }

    fn sbc16(&mut self, m: u16) -> u16 {
        let a = self.c;
        let inv = !m;
        let carry = self.flag(CARRY) as u32;
        if !self.flag(DECIMAL) {
            let sum = a as u32 + inv as u32 + carry;
            let r = sum as u16;
            self.set_flag(CARRY, sum > 0xFFFF);
            self.set_flag(OVERFLOW, (!(a ^ inv) & (a ^ r) & 0x8000) != 0);
            self.c = r;
            self.set_nz16(r);
            r
        } else {
            let mut r = (a & 0x000F) as i32 + (inv & 0x000F) as i32 + carry as i32;
            if r <= 0x000F {
                r -= 0x0006;
            }
            let mut c = r > 0x000F;
            let mut v = (a & 0x00F0) as i32 + (inv & 0x00F0) as i32 + ((c as i32) << 4) + (r & 0x000F);
            if v <= 0x00FF {
                v -= 0x0060;
            }
            c = v > 0x00FF;
            let mut w = (a & 0x0F00) as i32 + (inv & 0x0F00) as i32 + ((c as i32) << 8) + (v & 0x00FF);
            if w <= 0x0FFF {
                w -= 0x0600;
            }
            c = w > 0x0FFF;
            let mut x = (a & 0xF000) as i32 + (inv & 0xF000) as i32 + ((c as i32) << 12) + (w & 0x0FFF);
            let bin = a as u32 + inv as u32 + carry;
            self.set_flag(OVERFLOW, (!(a ^ inv) & (a ^ (bin as u16)) & 0x8000) != 0);
            if x <= 0xFFFF {
                x -= 0x6000;
            }
            let r16 = x as u16;
            self.set_flag(CARRY, x > 0xFFFF);
            self.c = r16;
            self.set_nz16(r16);
            r16
        }
    }

    fn cmp8(&mut self, a: u8, m: u8) -> u8 {
        let r = a.wrapping_sub(m);
        self.set_flag(CARRY, a >= m);
        self.set_nz8(r);
        r
    }

    fn cmp16(&mut self, a: u16, m: u16) -> u16 {
        let r = a.wrapping_sub(m);
        self.set_flag(CARRY, a >= m);
        self.set_nz16(r);
        r
    }
}

#[inline]
fn busy<B: Bus + ?Sized>(bus: &mut B) {
    bus.idle();
    bus.idle();
    bus.idle();
}

impl crate::cpu::Cpu {
    pub fn save(&self, w: &mut crate::state::Writer) {
        w.u16(self.c);
        w.u16(self.x);
        w.u16(self.y);
        w.u16(self.s);
        w.u16(self.d);
        w.u16(self.pc);
        w.u8(self.pbr);
        w.u8(self.dbr);
        w.u8(self.p);
        w.bool(self.e);
        w.bool(self.wai);
        w.bool(self.stp);
        w.bool(self.irq_line);
        w.bool(self.nmi_pending);
        w.bool(self.irq_pending);
        w.bool(self.reset_pending);
        w.bool(self.in_interrupt);
    }

    pub fn load(&mut self, r: &mut crate::state::Reader) -> Result<(), String> {
        self.c = r.u16()?;
        self.x = r.u16()?;
        self.y = r.u16()?;
        self.s = r.u16()?;
        self.d = r.u16()?;
        self.pc = r.u16()?;
        self.pbr = r.u8()?;
        self.dbr = r.u8()?;
        self.p = r.u8()?;
        self.e = r.bool()?;
        self.wai = r.bool()?;
        self.stp = r.bool()?;
        self.irq_line = r.bool()?;
        self.nmi_pending = r.bool()?;
        self.irq_pending = r.bool()?;
        self.reset_pending = r.bool()?;
        self.in_interrupt = r.bool()?;
        Ok(())
    }
}
