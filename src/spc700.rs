//! The SPC700 CPU (S-SMP sound CPU).
//!
//! 8-bit A/X/Y + SP/PSW, 64K address space, stack page at 0100..01FF, zero page
//! at 00xx or 01xx depending on PSW.P. Semantics and cycle behaviour follow the
//! ares SPC700 implementation (component/processor/spc700), which is itself
//! validated against the SingleStepTests SPC700 vectors used by
//! `tests/spc700_sst.rs`.
//!
//! The CPU is bus-agnostic like the 65816 core: [`SpcBus`] supplies the 64K
//! memory (RAM, I/O ports, DSP register file, boot ROM). Each bus access is one
//! SPC700 cycle; the machine clocks the APU from the 65816's cycle count using
//! the 24:1 ratio (1024 kHz vs 21.477 MHz master clock... see machine.rs).

/// PSW flag bits.
pub const C: u8 = 0x01;
pub const Z: u8 = 0x02;
pub const I: u8 = 0x04;
pub const H: u8 = 0x08;
pub const B: u8 = 0x10;
pub const P: u8 = 0x20;
pub const V: u8 = 0x40;
pub const N: u8 = 0x80;

/// The memory bus for the SPC700.
pub trait SpcBus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// One idle SPC700 cycle (no bus transaction).
    fn idle(&mut self);
    /// Total SPC700 cycles elapsed on this bus (monotonic).
    fn cycles(&self) -> u64;
}

/// ALU operations on 8-bit values. `fp` handlers in the C++ code map here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Alu {
    Adc,
    And,
    Asl,
    Cmp,
    Dec,
    Eor,
    Inc,
    Ld,
    Lsr,
    Or,
    Rol,
    Ror,
    Sbc,
}

/// The SPC700 CPU state.
#[derive(Clone, Debug)]
pub struct Spc {
    pub pc: u16,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub psw: u8,
    pub wait: bool,
    pub stop: bool,
    /// Total SPC700 cycles consumed.
    pub cycles: u64,
}

impl Default for Spc {
    fn default() -> Self {
        Self::new()
    }
}

impl Spc {
    pub fn new() -> Self {
        Self { pc: 0, a: 0, x: 0, y: 0, sp: 0xEF, psw: 0x02, wait: false, stop: false, cycles: 0 }
    }

    /// Power-on state (ares `SPC700::power()`), before the boot ROM runs.
    pub fn power(&mut self) {
        self.pc = 0;
        self.a = 0;
        self.x = 0;
        self.y = 0;
        self.sp = 0xEF;
        self.psw = 0x02;
        self.wait = false;
        self.stop = false;
    }

    /// Read the reset vector at FFFE/FFFF and start there (after IPL).
    pub fn reset<B: SpcBus>(&mut self, bus: &mut B) {
        self.pc = bus.read(0xFFFE) as u16 | ((bus.read(0xFFFF) as u16) << 8);
        self.a = 0;
        self.x = 0;
        self.y = 0;
        self.sp = 0xEF;
        self.psw = 0x02;
        self.wait = false;
        self.stop = false;
    }

    fn flag(&self, f: u8) -> bool {
        self.psw & f != 0
    }
    fn set_flag(&mut self, f: u8, on: bool) {
        if on {
            self.psw |= f;
        } else {
            self.psw &= !f;
        }
    }
    fn cf(&self) -> bool { self.flag(C) }
    fn zf(&self) -> bool { self.flag(Z) }
    fn hf(&self) -> bool { self.flag(H) }
    fn pf(&self) -> bool { self.flag(P) }
    fn vf(&self) -> bool { self.flag(V) }
    fn nf(&self) -> bool { self.flag(N) }

    /// Zero-page load/store: page selected by PSW.P.
    fn load<B: SpcBus>(&mut self, bus: &mut B, aa: u8) -> u8 {
        let addr = ((self.pf() as u16) << 8) | aa as u16;
        bus.read(addr)
    }
    fn store<B: SpcBus>(&mut self, bus: &mut B, aa: u8, v: u8) {
        let addr = ((self.pf() as u16) << 8) | aa as u16;
        bus.write(addr, v);
    }
    fn push<B: SpcBus>(&mut self, bus: &mut B, v: u8) {
        bus.write(0x0100 | self.sp as u16, v);
        self.sp = self.sp.wrapping_sub(1);
    }
    fn pull<B: SpcBus>(&mut self, bus: &mut B) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        bus.read(0x0100 | self.sp as u16)
    }
    fn fetch<B: SpcBus>(&mut self, bus: &mut B) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    fn set_nz8(&mut self, v: u8) {
        self.set_flag(Z, v == 0);
        self.set_flag(N, v & 0x80 != 0);
    }

    // ------------------------------------------------------------------
    // ALU algorithms (match ares algorithms.cpp exactly)
    // ------------------------------------------------------------------

    fn alu(&mut self, op: Alu, x: u8, y: u8) -> u8 {
        match op {
            Alu::Adc => {
                let z = x as u16 + y as u16 + self.cf() as u16;
                self.set_flag(C, z > 0xFF);
                let r = z as u8;
                self.set_flag(Z, r == 0);
                self.set_flag(H, ((x ^ y ^ z as u8) & 0x10) != 0);
                self.set_flag(V, (!(x ^ y) & (x ^ z as u8) & 0x80) != 0);
                self.set_flag(N, z & 0x80 != 0);
                r
            }
            Alu::And => {
                let r = x & y;
                self.set_nz8(r);
                r
            }
            Alu::Asl => {
                self.set_flag(C, x & 0x80 != 0);
                let r = x << 1;
                self.set_nz8(r);
                r
            }
            Alu::Cmp => {
                let z = x as i16 - y as i16;
                self.set_flag(C, z >= 0);
                self.set_flag(Z, z as u8 == 0);
                self.set_flag(N, z & 0x80 != 0);
                x
            }
            Alu::Dec => {
                let r = x.wrapping_sub(1);
                self.set_nz8(r);
                r
            }
            Alu::Eor => {
                let r = x ^ y;
                self.set_nz8(r);
                r
            }
            Alu::Inc => {
                let r = x.wrapping_add(1);
                self.set_nz8(r);
                r
            }
            Alu::Ld => {
                self.set_nz8(y);
                y
            }
            Alu::Lsr => {
                self.set_flag(C, x & 1 != 0);
                let r = x >> 1;
                self.set_nz8(r);
                r
            }
            Alu::Or => {
                let r = x | y;
                self.set_nz8(r);
                r
            }
            Alu::Rol => {
                let carry = self.cf();
                self.set_flag(C, x & 0x80 != 0);
                let r = (x << 1) | (carry as u8);
                self.set_nz8(r);
                r
            }
            Alu::Ror => {
                let carry = self.cf();
                self.set_flag(C, x & 1 != 0);
                let r = ((carry as u8) << 7) | (x >> 1);
                self.set_nz8(r);
                r
            }
            Alu::Sbc => self.alu(Alu::Adc, x, !y),
        }
    }

    /// Unary ALU (modify operations: ASL/ROL/LSR/ROR/INC/DEC).
    fn alu1(&mut self, op: Alu, x: u8) -> u8 {
        self.alu(op, x, 0)
    }

    // 16-bit word algorithms.
    fn adc16(&mut self, x: u16, y: u16) -> u16 {
        // ares algorithmADW: CF is cleared before the low-byte ADC, so the
        // 16-bit add never takes the C flag in as carry-in.
        self.set_flag(C, false);
        let lo = self.alu(Alu::Adc, x as u8, y as u8);
        let hi = self.alu(Alu::Adc, (x >> 8) as u8, (y >> 8) as u8);
        let z = lo as u16 | ((hi as u16) << 8);
        self.set_flag(Z, z == 0);
        z
    }
    fn sbc16(&mut self, x: u16, y: u16) -> u16 {
        self.set_flag(C, true);
        let lo = self.alu(Alu::Sbc, x as u8, y as u8);
        let hi = self.alu(Alu::Sbc, (x >> 8) as u8, (y >> 8) as u8);
        let z = lo as u16 | ((hi as u16) << 8);
        self.set_flag(Z, z == 0);
        z
    }
    fn cpw(&mut self, x: u16, y: u16) {
        let z = x as i32 - y as i32;
        self.set_flag(C, z >= 0);
        self.set_flag(Z, z as u16 == 0);
        self.set_flag(N, z & 0x8000 != 0);
    }

    // ------------------------------------------------------------------
    // Instruction handlers (one per ares instructionXxx)
    // ------------------------------------------------------------------

    fn i_absolute_bit_modify<B: SpcBus>(&mut self, bus: &mut B, mode: u8) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        let bit = (address >> 13) as u8;
        address &= 0x1fff;
        let mut data = bus.read(address);
        match mode {
            0 => { bus.idle(); let on = data & (1 << bit) != 0; self.set_flag(C, self.cf() || on); }
            1 => { bus.idle(); let on = data & (1 << bit) == 0; self.set_flag(C, self.cf() || on); }
            2 => { let on = data & (1 << bit) != 0; self.set_flag(C, self.cf() && on); }
            3 => { let on = data & (1 << bit) == 0; self.set_flag(C, self.cf() && on); }
            4 => { bus.idle(); let on = data & (1 << bit) != 0; self.set_flag(C, self.cf() ^ on); }
            5 => { let on = data & (1 << bit) != 0; self.set_flag(C, on); }
            6 => {
                bus.idle();
                if self.cf() { data |= 1 << bit; } else { data &= !(1 << bit); }
                bus.write(address, data);
            }
            _ => {
                data ^= 1 << bit;
                bus.write(address, data);
            }
        }
    }

    fn i_absolute_bit_set<B: SpcBus>(&mut self, bus: &mut B, bit: u8, value: bool) {
        let address = self.fetch(bus);
        let mut data = self.load(bus, address);
        if value { data |= 1 << bit; } else { data &= !(1 << bit); }
        self.store(bus, address, data);
    }

    fn i_absolute_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, target: Target) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        let data = bus.read(address);
        let old = target.get(self);
        let r = self.alu(op, old, data);
        target.set(self, r);
    }

    fn i_absolute_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        let data = bus.read(address);
        let r = self.alu1(op, data);
        bus.write(address, r);
    }

    fn i_absolute_write<B: SpcBus>(&mut self, bus: &mut B, data: Target) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        bus.read(address);
        let v = data.get(self);
        bus.write(address, v);
    }

    fn i_absolute_indexed_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, index: Index) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        bus.idle();
        let idx = index.get(self);
        let data = bus.read(address.wrapping_add(idx as u16));
        let r = self.alu(op, self.a, data);
        self.a = r;
    }

    fn i_absolute_indexed_write<B: SpcBus>(&mut self, bus: &mut B, index: Index) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        bus.idle();
        let a = address.wrapping_add(index.get(self) as u16);
        bus.read(a);
        bus.write(a, self.a);
    }

    fn i_branch<B: SpcBus>(&mut self, bus: &mut B, take: bool) {
        let data = self.fetch(bus) as i8;
        if !take { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(data as i16);
    }

    fn i_branch_bit<B: SpcBus>(&mut self, bus: &mut B, bit: u8, match_: bool) {
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        bus.idle();
        let displacement = self.fetch(bus) as i8;
        if (data & (1 << bit) != 0) != match_ { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(displacement as i16);
    }

    fn i_branch_not_direct<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        bus.idle();
        let displacement = self.fetch(bus) as i8;
        if self.a == data { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(displacement as i16);
    }

    fn i_branch_not_direct_decrement<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        let data = self.load(bus, address).wrapping_sub(1);
        self.store(bus, address, data);
        let displacement = self.fetch(bus) as i8;
        if data == 0 { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(displacement as i16);
    }

    fn i_branch_not_direct_indexed<B: SpcBus>(&mut self, bus: &mut B, index: Index) {
        let address = self.fetch(bus);
        bus.idle();
        let data = self.load(bus, address.wrapping_add(index.get(self)));
        bus.idle();
        let displacement = self.fetch(bus) as i8;
        if self.a == data { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(displacement as i16);
    }

    fn i_branch_not_y_decrement<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        let displacement = self.fetch(bus) as i8;
        self.y = self.y.wrapping_sub(1);
        if self.y == 0 { return; }
        bus.idle();
        bus.idle();
        self.pc = self.pc.wrapping_add_signed(displacement as i16);
    }

    fn i_break<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        self.push(bus, self.psw);
        bus.idle();
        let lo = bus.read(0xFFDE) as u16;
        let hi = bus.read(0xFFDF) as u16;
        self.pc = lo | (hi << 8);
        self.set_flag(I, false);
        self.set_flag(B, true);
    }

    fn i_call_absolute<B: SpcBus>(&mut self, bus: &mut B) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        bus.idle();
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        bus.idle();
        bus.idle();
        self.pc = address;
    }

    fn i_call_page<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        bus.idle();
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        bus.idle();
        self.pc = 0xFF00 | address as u16;
    }

    fn i_call_table<B: SpcBus>(&mut self, bus: &mut B, vector: u8) {
        bus.read(self.pc);
        bus.idle();
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        bus.idle();
        let address = 0xFFDEu16.wrapping_sub((vector as u16) << 1);
        let lo = bus.read(address) as u16;
        let hi = bus.read(address.wrapping_add(1)) as u16;
        self.pc = lo | (hi << 8);
    }

    fn i_complement_carry<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        let c = !self.cf();
        self.set_flag(C, c);
    }

    fn i_decimal_adjust_add<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        let mut a = self.a;
        if self.cf() || a > 0x99 {
            a = a.wrapping_add(0x60);
            self.set_flag(C, true);
        }
        if self.hf() || (a & 0x0F) > 0x09 {
            a = a.wrapping_add(0x06);
        }
        self.a = a;
        self.set_flag(Z, a == 0);
        self.set_flag(N, a & 0x80 != 0);
    }

    fn i_decimal_adjust_sub<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        let mut a = self.a;
        if !self.cf() || a > 0x99 {
            a = a.wrapping_sub(0x60);
            self.set_flag(C, false);
        }
        if !self.hf() || (a & 0x0F) > 0x09 {
            a = a.wrapping_sub(0x06);
        }
        self.a = a;
        self.set_flag(Z, a == 0);
        self.set_flag(N, a & 0x80 != 0);
    }

    fn i_direct_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, target: Target) {
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        let old = target.get(self);
        let r = self.alu(op, old, data);
        target.set(self, r);
    }

    fn i_direct_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        let r = self.alu1(op, data);
        self.store(bus, address, r);
    }

    fn i_direct_write<B: SpcBus>(&mut self, bus: &mut B, data: Target) {
        let address = self.fetch(bus);
        self.load(bus, address);
        let v = data.get(self);
        self.store(bus, address, v);
    }

    fn i_direct_direct_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        let source = self.fetch(bus);
        let rhs = self.load(bus, source);
        let target = self.fetch(bus);
        let lhs = self.load(bus, target);
        let r = self.alu(op, lhs, rhs);
        self.store(bus, target, r);
    }

    /// CMP dd,ss (0x69): compare [dd] with [ss]; no store, ends with an idle.
    fn i_direct_direct_compare<B: SpcBus>(&mut self, bus: &mut B) {
        let source = self.fetch(bus);
        let rhs = self.load(bus, source);
        let target = self.fetch(bus);
        let lhs = self.load(bus, target);
        let _ = self.alu(Alu::Cmp, lhs, rhs);
        bus.idle();
    }

    /// CMP dd,#imm (0x78): compare [dd] with the immediate; no store.
    fn i_direct_immediate_compare<B: SpcBus>(&mut self, bus: &mut B) {
        let immediate = self.fetch(bus);
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        let _ = self.alu(Alu::Cmp, data, immediate);
        bus.idle();
    }

    /// CMP (X),(Y) (0x79): compare [X] with [Y]; no store.
    fn i_indirect_x_compare_indirect_y<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        let rhs = self.load(bus, self.y);
        let lhs = self.load(bus, self.x);
        let _ = self.alu(Alu::Cmp, lhs, rhs);
        bus.idle();
    }

    fn i_direct_direct_write<B: SpcBus>(&mut self, bus: &mut B) {
        let source = self.fetch(bus);
        let rhs = self.load(bus, source);
        let target = self.fetch(bus);
        self.store(bus, target, rhs);
    }

    fn i_direct_immediate_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        let immediate = self.fetch(bus);
        let address = self.fetch(bus);
        let data = self.load(bus, address);
        let r = self.alu(op, data, immediate);
        self.store(bus, address, r);
    }

    fn i_direct_immediate_write<B: SpcBus>(&mut self, bus: &mut B) {
        let immediate = self.fetch(bus);
        let address = self.fetch(bus);
        self.load(bus, address);
        self.store(bus, address, immediate);
    }

    fn i_direct_compare_word<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        let lo = self.load(bus, address.wrapping_add(0)) as u16;
        let hi = self.load(bus, address.wrapping_add(1)) as u16;
        let data = lo | (hi << 8);
        let ya = ((self.y as u16) << 8) | self.a as u16;
        self.cpw(ya, data);
    }

    fn i_direct_read_word<B: SpcBus>(&mut self, bus: &mut B, add: bool) {
        let address = self.fetch(bus);
        let lo = self.load(bus, address.wrapping_add(0)) as u16;
        bus.idle();
        let hi = self.load(bus, address.wrapping_add(1)) as u16;
        let data = lo | (hi << 8);
        let ya = ((self.y as u16) << 8) | self.a as u16;
        let r = if add { self.adc16(ya, data) } else { self.sbc16(ya, data) };
        self.a = r as u8;
        self.y = (r >> 8) as u8;
    }

    fn i_direct_modify_word<B: SpcBus>(&mut self, bus: &mut B, adjust: i32) {
        let address = self.fetch(bus);
        let lo = self.load(bus, address.wrapping_add(0)) as u16;
        let mut data = (lo as i32).wrapping_add(adjust);
        self.store(bus, address.wrapping_add(0), data as u8);
        let hi = self.load(bus, address.wrapping_add(1)) as u16;
        data = data.wrapping_add((hi as i32) << 8);
        self.store(bus, address.wrapping_add(1), (data >> 8) as u8);
        let d = data as u16;
        self.set_flag(Z, d == 0);
        self.set_flag(N, d & 0x8000 != 0);
    }

    fn i_direct_write_word<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        self.load(bus, address.wrapping_add(0));
        self.store(bus, address.wrapping_add(0), self.a);
        self.store(bus, address.wrapping_add(1), self.y);
    }

    fn i_direct_indexed_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, target: Target, index: Index) {
        let address = self.fetch(bus);
        bus.idle();
        let data = self.load(bus, address.wrapping_add(index.get(self)));
        let old = target.get(self);
        let r = self.alu(op, old, data);
        target.set(self, r);
    }

    fn i_direct_indexed_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu, index: Index) {
        let address = self.fetch(bus);
        bus.idle();
        let aa = address.wrapping_add(index.get(self));
        let data = self.load(bus, aa);
        let r = self.alu1(op, data);
        self.store(bus, aa, r);
    }

    fn i_direct_indexed_write<B: SpcBus>(&mut self, bus: &mut B, data: Target, index: Index) {
        let address = self.fetch(bus);
        bus.idle();
        let aa = address.wrapping_add(index.get(self));
        self.load(bus, aa);
        let v = data.get(self);
        self.store(bus, aa, v);
    }

    fn i_load_word<B: SpcBus>(&mut self, bus: &mut B) {
        let address = self.fetch(bus);
        let lo = self.load(bus, address.wrapping_add(0)) as u16;
        bus.idle();
        let hi = self.load(bus, address.wrapping_add(1)) as u16;
        let data = lo | (hi << 8);
        self.a = data as u8;
        self.y = (data >> 8) as u8;
        self.set_flag(Z, data == 0);
        self.set_flag(N, data & 0x8000 != 0);
    }

    /// DIV YA,X (0x9E): mirrors ares `instructionDivide`, including the odd
    /// overflow path the S-SMP takes when the quotient needs more than 8 bits
    /// (and X=0, which falls through to that path with a 256 divisor).
    fn i_divide<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        for _ in 0..10 { bus.idle(); }
        let ya = ((self.y as u16) << 8) | self.a as u16;
        let x = self.x as u16;
        let y = self.y as u16;
        self.set_flag(H, (self.y & 0x0F) >= (self.x & 0x0F));
        self.set_flag(V, y >= x);
        if y < (x << 1) {
            // Quotient fits in 9 bits.
            self.a = (ya / x.max(1)) as u8;
            self.y = (ya % x.max(1)) as u8;
        } else {
            // Overflow: the S-SMP's odd result, computed with 256-X as divisor.
            let t = ya.wrapping_sub(x << 9);
            let d = 256u16.wrapping_sub(x);
            let q = t.checked_div(d).unwrap_or(0);
            let r = t.checked_rem(d).unwrap_or(0);
            self.a = 255u16.wrapping_sub(q) as u8;
            self.y = x.wrapping_add(r) as u8;
        }
        self.set_flag(Z, self.a == 0);
        self.set_flag(N, self.a & 0x80 != 0);
    }

    fn i_exchange_nibble<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        bus.idle();
        bus.idle();
        self.a = self.a.rotate_left(4);
        self.set_nz8(self.a);
    }

    fn i_flag_set<B: SpcBus>(&mut self, bus: &mut B, flag: Flag, value: bool) {
        bus.read(self.pc);
        if flag == Flag::I { bus.idle(); }
        self.set_flag(flag.bit(), value);
    }

    fn i_immediate_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, target: Target) {
        let data = self.fetch(bus);
        let old = target.get(self);
        let r = self.alu(op, old, data);
        target.set(self, r);
    }

    fn i_implied_modify<B: SpcBus>(&mut self, bus: &mut B, op: Alu, target: Target) {
        bus.read(self.pc);
        let old = target.get(self);
        let r = self.alu1(op, old);
        target.set(self, r);
    }

    fn i_indexed_indirect_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, index: Index) {
        let indirect = self.fetch(bus);
        bus.idle();
        let ii = indirect.wrapping_add(index.get(self));
        let lo = self.load(bus, ii) as u16;
        let hi = self.load(bus, ii.wrapping_add(1)) as u16;
        let address = lo | (hi << 8);
        let data = bus.read(address);
        let r = self.alu(op, self.a, data);
        self.a = r;
    }

    fn i_indexed_indirect_write<B: SpcBus>(&mut self, bus: &mut B, data: Target, index: Index) {
        let indirect = self.fetch(bus);
        bus.idle();
        let ii = indirect.wrapping_add(index.get(self));
        let lo = self.load(bus, ii) as u16;
        let hi = self.load(bus, ii.wrapping_add(1)) as u16;
        let address = lo | (hi << 8);
        bus.read(address);
        let v = data.get(self);
        bus.write(address, v);
    }

    fn i_indirect_indexed_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu, index: Index) {
        let indirect = self.fetch(bus);
        bus.idle();
        let lo = self.load(bus, indirect) as u16;
        let hi = self.load(bus, indirect.wrapping_add(1)) as u16;
        let address = (lo | (hi << 8)).wrapping_add(index.get(self) as u16);
        let data = bus.read(address);
        let r = self.alu(op, self.a, data);
        self.a = r;
    }

    fn i_indirect_indexed_write<B: SpcBus>(&mut self, bus: &mut B, data: Target, index: Index) {
        let indirect = self.fetch(bus);
        let lo = self.load(bus, indirect) as u16;
        let hi = self.load(bus, indirect.wrapping_add(1)) as u16;
        let address = (lo | (hi << 8)).wrapping_add(index.get(self) as u16);
        bus.idle();
        bus.read(address);
        let v = data.get(self);
        bus.write(address, v);
    }

    fn i_indirect_x_read<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        bus.read(self.pc);
        let data = self.load(bus, self.x);
        let r = self.alu(op, self.a, data);
        self.a = r;
    }

    fn i_indirect_x_write<B: SpcBus>(&mut self, bus: &mut B, data: Target) {
        bus.read(self.pc);
        self.load(bus, self.x);
        let v = data.get(self);
        self.store(bus, self.x, v);
    }

    fn i_indirect_x_increment_read<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        let data = self.load(bus, self.x);
        self.x = self.x.wrapping_add(1);
        bus.idle();
        self.set_nz8(data);
        self.a = data;
    }

    fn i_indirect_x_increment_write<B: SpcBus>(&mut self, bus: &mut B, data: Target) {
        bus.read(self.pc);
        bus.idle();
        let v = data.get(self);
        self.store(bus, self.x, v);
        self.x = self.x.wrapping_add(1);
    }

    fn i_indirect_x_write_indirect_y<B: SpcBus>(&mut self, bus: &mut B, op: Alu) {
        bus.read(self.pc);
        let rhs = self.load(bus, self.y);
        let lhs = self.load(bus, self.x);
        let r = self.alu(op, lhs, rhs);
        self.store(bus, self.x, r);
    }

    fn i_jump_absolute<B: SpcBus>(&mut self, bus: &mut B) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        self.pc = address;
    }

    fn i_jump_indirect_x<B: SpcBus>(&mut self, bus: &mut B) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        bus.idle();
        let a = address.wrapping_add(self.x as u16);
        let lo = bus.read(a) as u16;
        let hi = bus.read(a.wrapping_add(1)) as u16;
        self.pc = lo | (hi << 8);
    }

    fn i_multiply<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        for _ in 0..7 { bus.idle(); }
        let ya = (self.y as u16) * (self.a as u16);
        self.a = ya as u8;
        self.y = (ya >> 8) as u8;
        self.set_flag(Z, self.y == 0);
        self.set_flag(N, self.y & 0x80 != 0);
    }

    fn i_overflow_clear<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        self.set_flag(H, false);
        self.set_flag(V, false);
    }

    fn i_pull<B: SpcBus>(&mut self, bus: &mut B, target: Target) {
        bus.read(self.pc);
        bus.idle();
        let v = self.pull(bus);
        target.set(self, v);
    }

    fn i_pull_p<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        self.psw = self.pull(bus);
    }

    fn i_push<B: SpcBus>(&mut self, bus: &mut B, v: u8) {
        bus.read(self.pc);
        self.push(bus, v);
        bus.idle();
    }

    fn i_return_interrupt<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        self.psw = self.pull(bus);
        let lo = self.pull(bus) as u16;
        let hi = self.pull(bus) as u16;
        self.pc = lo | (hi << 8);
    }

    fn i_return_subroutine<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
        bus.idle();
        let lo = self.pull(bus) as u16;
        let hi = self.pull(bus) as u16;
        self.pc = lo | (hi << 8);
    }

    fn i_test_set_bits_absolute<B: SpcBus>(&mut self, bus: &mut B, set: bool) {
        let mut address = self.fetch(bus) as u16;
        address |= (self.fetch(bus) as u16) << 8;
        let data = bus.read(address);
        let diff = self.a.wrapping_sub(data);
        self.set_flag(Z, diff == 0);
        self.set_flag(N, diff & 0x80 != 0);
        bus.read(address);
        bus.write(address, if set { data | self.a } else { data & !self.a });
    }

    fn i_transfer<B: SpcBus>(&mut self, bus: &mut B, from: Target, to: Target) {
        bus.read(self.pc);
        let v = from.get(self);
        to.set(self, v);
        if to != Target::SP {
            self.set_nz8(v);
        }
    }

    fn i_no_operation<B: SpcBus>(&mut self, bus: &mut B) {
        bus.read(self.pc);
    }

    /// Execute one instruction, returning the SPC700 cycles consumed.
    pub fn step<B: SpcBus>(&mut self, bus: &mut B) -> u8 {
        if self.wait || self.stop {
            bus.read(self.pc);
            bus.idle();
            self.cycles += 2;
            return 2;
        }
        let before = bus.cycles();
        let op = self.fetch(bus);
        self.exec(op, bus);
        let used = bus.cycles().wrapping_sub(before) as u8;
        self.cycles += used as u64;
        used
    }

    fn exec<B: SpcBus>(&mut self, op: u8, bus: &mut B) {
        match op {
            0x00 => self.i_no_operation(bus),
            0x01 => self.i_call_table(bus, 0),
            0x02 => self.i_absolute_bit_set(bus, 0, true),
            0x03 => self.i_branch_bit(bus, 0, true),
            0x04 => self.i_direct_read(bus, Alu::Or, Target::A),
            0x05 => self.i_absolute_read(bus, Alu::Or, Target::A),
            0x06 => self.i_indirect_x_read(bus, Alu::Or),
            0x07 => self.i_indexed_indirect_read(bus, Alu::Or, Index::X),
            0x08 => self.i_immediate_read(bus, Alu::Or, Target::A),
            0x09 => self.i_direct_direct_modify(bus, Alu::Or),
            0x0A => self.i_absolute_bit_modify(bus, 0),
            0x0B => self.i_direct_modify(bus, Alu::Asl),
            0x0C => self.i_absolute_modify(bus, Alu::Asl),
            0x0D => self.i_push(bus, self.psw),
            0x0E => self.i_test_set_bits_absolute(bus, true),
            0x0F => self.i_break(bus),
            0x10 => { let take = !self.nf(); self.i_branch(bus, take); }
            0x11 => self.i_call_table(bus, 1),
            0x12 => self.i_absolute_bit_set(bus, 0, false),
            0x13 => self.i_branch_bit(bus, 0, false),
            0x14 => self.i_direct_indexed_read(bus, Alu::Or, Target::A, Index::X),
            0x15 => self.i_absolute_indexed_read(bus, Alu::Or, Index::X),
            0x16 => self.i_absolute_indexed_read(bus, Alu::Or, Index::Y),
            0x17 => self.i_indirect_indexed_read(bus, Alu::Or, Index::Y),
            0x18 => self.i_direct_immediate_modify(bus, Alu::Or),
            0x19 => self.i_indirect_x_write_indirect_y(bus, Alu::Or),
            0x1A => self.i_direct_modify_word(bus, -1),
            0x1B => self.i_direct_indexed_modify(bus, Alu::Asl, Index::X),
            0x1C => self.i_implied_modify(bus, Alu::Asl, Target::A),
            0x1D => self.i_implied_modify(bus, Alu::Dec, Target::X),
            0x1E => self.i_absolute_read(bus, Alu::Cmp, Target::X),
            0x1F => self.i_jump_indirect_x(bus),
            0x20 => self.i_flag_set(bus, Flag::P, false),
            0x21 => self.i_call_table(bus, 2),
            0x22 => self.i_absolute_bit_set(bus, 1, true),
            0x23 => self.i_branch_bit(bus, 1, true),
            0x24 => self.i_direct_read(bus, Alu::And, Target::A),
            0x25 => self.i_absolute_read(bus, Alu::And, Target::A),
            0x26 => self.i_indirect_x_read(bus, Alu::And),
            0x27 => self.i_indexed_indirect_read(bus, Alu::And, Index::X),
            0x28 => self.i_immediate_read(bus, Alu::And, Target::A),
            0x29 => self.i_direct_direct_modify(bus, Alu::And),
            0x2A => self.i_absolute_bit_modify(bus, 1),
            0x2B => self.i_direct_modify(bus, Alu::Rol),
            0x2C => self.i_absolute_modify(bus, Alu::Rol),
            0x2D => self.i_push(bus, self.a),
            0x2E => self.i_branch_not_direct(bus),
            0x2F => self.i_branch(bus, true),
            0x30 => { let take = self.nf(); self.i_branch(bus, take); }
            0x31 => self.i_call_table(bus, 3),
            0x32 => self.i_absolute_bit_set(bus, 1, false),
            0x33 => self.i_branch_bit(bus, 1, false),
            0x34 => self.i_direct_indexed_read(bus, Alu::And, Target::A, Index::X),
            0x35 => self.i_absolute_indexed_read(bus, Alu::And, Index::X),
            0x36 => self.i_absolute_indexed_read(bus, Alu::And, Index::Y),
            0x37 => self.i_indirect_indexed_read(bus, Alu::And, Index::Y),
            0x38 => self.i_direct_immediate_modify(bus, Alu::And),
            0x39 => self.i_indirect_x_write_indirect_y(bus, Alu::And),
            0x3A => self.i_direct_modify_word(bus, 1),
            0x3B => self.i_direct_indexed_modify(bus, Alu::Rol, Index::X),
            0x3C => self.i_implied_modify(bus, Alu::Rol, Target::A),
            0x3D => self.i_implied_modify(bus, Alu::Inc, Target::X),
            0x3E => self.i_direct_read(bus, Alu::Cmp, Target::X),
            0x3F => self.i_call_absolute(bus),
            0x40 => self.i_flag_set(bus, Flag::P, true),
            0x41 => self.i_call_table(bus, 4),
            0x42 => self.i_absolute_bit_set(bus, 2, true),
            0x43 => self.i_branch_bit(bus, 2, true),
            0x44 => self.i_direct_read(bus, Alu::Eor, Target::A),
            0x45 => self.i_absolute_read(bus, Alu::Eor, Target::A),
            0x46 => self.i_indirect_x_read(bus, Alu::Eor),
            0x47 => self.i_indexed_indirect_read(bus, Alu::Eor, Index::X),
            0x48 => self.i_immediate_read(bus, Alu::Eor, Target::A),
            0x49 => self.i_direct_direct_modify(bus, Alu::Eor),
            0x4A => self.i_absolute_bit_modify(bus, 2),
            0x4B => self.i_direct_modify(bus, Alu::Lsr),
            0x4C => self.i_absolute_modify(bus, Alu::Lsr),
            0x4D => self.i_push(bus, self.x),
            0x4E => self.i_test_set_bits_absolute(bus, false),
            0x4F => self.i_call_page(bus),
            0x50 => { let take = !self.vf(); self.i_branch(bus, take); }
            0x51 => self.i_call_table(bus, 5),
            0x52 => self.i_absolute_bit_set(bus, 2, false),
            0x53 => self.i_branch_bit(bus, 2, false),
            0x54 => self.i_direct_indexed_read(bus, Alu::Eor, Target::A, Index::X),
            0x55 => self.i_absolute_indexed_read(bus, Alu::Eor, Index::X),
            0x56 => self.i_absolute_indexed_read(bus, Alu::Eor, Index::Y),
            0x57 => self.i_indirect_indexed_read(bus, Alu::Eor, Index::Y),
            0x58 => self.i_direct_immediate_modify(bus, Alu::Eor),
            0x59 => self.i_indirect_x_write_indirect_y(bus, Alu::Eor),
            0x5A => self.i_direct_compare_word(bus),
            0x5B => self.i_direct_indexed_modify(bus, Alu::Lsr, Index::X),
            0x5C => self.i_implied_modify(bus, Alu::Lsr, Target::A),
            0x5D => self.i_transfer(bus, Target::A, Target::X),
            0x5E => self.i_absolute_read(bus, Alu::Cmp, Target::Y),
            0x5F => self.i_jump_absolute(bus),
            0x60 => self.i_flag_set(bus, Flag::C, false),
            0x61 => self.i_call_table(bus, 6),
            0x62 => self.i_absolute_bit_set(bus, 3, true),
            0x63 => self.i_branch_bit(bus, 3, true),
            0x64 => self.i_direct_read(bus, Alu::Cmp, Target::A),
            0x65 => self.i_absolute_read(bus, Alu::Cmp, Target::A),
            0x66 => self.i_indirect_x_read(bus, Alu::Cmp),
            0x67 => self.i_indexed_indirect_read(bus, Alu::Cmp, Index::X),
            0x68 => self.i_immediate_read(bus, Alu::Cmp, Target::A),
            0x69 => self.i_direct_direct_compare(bus),
            0x6A => self.i_absolute_bit_modify(bus, 3),
            0x6B => self.i_direct_modify(bus, Alu::Ror),
            0x6C => self.i_absolute_modify(bus, Alu::Ror),
            0x6D => self.i_push(bus, self.y),
            0x6E => self.i_branch_not_direct_decrement(bus),
            0x6F => self.i_return_subroutine(bus),
            0x70 => { let take = self.vf(); self.i_branch(bus, take); }
            0x71 => self.i_call_table(bus, 7),
            0x72 => self.i_absolute_bit_set(bus, 3, false),
            0x73 => self.i_branch_bit(bus, 3, false),
            0x74 => self.i_direct_indexed_read(bus, Alu::Cmp, Target::A, Index::X),
            0x75 => self.i_absolute_indexed_read(bus, Alu::Cmp, Index::X),
            0x76 => self.i_absolute_indexed_read(bus, Alu::Cmp, Index::Y),
            0x77 => self.i_indirect_indexed_read(bus, Alu::Cmp, Index::Y),
            0x78 => self.i_direct_immediate_compare(bus),
            0x79 => self.i_indirect_x_compare_indirect_y(bus),
            0x7A => self.i_direct_read_word(bus, true),
            0x7B => self.i_direct_indexed_modify(bus, Alu::Ror, Index::X),
            0x7C => self.i_implied_modify(bus, Alu::Ror, Target::A),
            0x7D => self.i_transfer(bus, Target::X, Target::A),
            0x7E => self.i_direct_read(bus, Alu::Cmp, Target::Y),
            0x7F => self.i_return_interrupt(bus),
            0x80 => self.i_flag_set(bus, Flag::C, true),
            0x81 => self.i_call_table(bus, 8),
            0x82 => self.i_absolute_bit_set(bus, 4, true),
            0x83 => self.i_branch_bit(bus, 4, true),
            0x84 => self.i_direct_read(bus, Alu::Adc, Target::A),
            0x85 => self.i_absolute_read(bus, Alu::Adc, Target::A),
            0x86 => self.i_indirect_x_read(bus, Alu::Adc),
            0x87 => self.i_indexed_indirect_read(bus, Alu::Adc, Index::X),
            0x88 => self.i_immediate_read(bus, Alu::Adc, Target::A),
            0x89 => self.i_direct_direct_modify(bus, Alu::Adc),
            0x8A => self.i_absolute_bit_modify(bus, 4),
            0x8B => self.i_direct_modify(bus, Alu::Dec),
            0x8C => self.i_absolute_modify(bus, Alu::Dec),
            0x8D => self.i_immediate_read(bus, Alu::Ld, Target::Y),
            0x8E => self.i_pull_p(bus),
            0x8F => self.i_direct_immediate_write(bus),
            0x90 => { let take = !self.cf(); self.i_branch(bus, take); }
            0x91 => self.i_call_table(bus, 9),
            0x92 => self.i_absolute_bit_set(bus, 4, false),
            0x93 => self.i_branch_bit(bus, 4, false),
            0x94 => self.i_direct_indexed_read(bus, Alu::Adc, Target::A, Index::X),
            0x95 => self.i_absolute_indexed_read(bus, Alu::Adc, Index::X),
            0x96 => self.i_absolute_indexed_read(bus, Alu::Adc, Index::Y),
            0x97 => self.i_indirect_indexed_read(bus, Alu::Adc, Index::Y),
            0x98 => self.i_direct_immediate_modify(bus, Alu::Adc),
            0x99 => self.i_indirect_x_write_indirect_y(bus, Alu::Adc),
            0x9A => self.i_direct_read_word(bus, false),
            0x9B => self.i_direct_indexed_modify(bus, Alu::Dec, Index::X),
            0x9C => self.i_implied_modify(bus, Alu::Dec, Target::A),
            0x9D => self.i_transfer(bus, Target::SP, Target::X),
            0x9E => self.i_divide(bus),
            0x9F => self.i_exchange_nibble(bus),
            0xA0 => self.i_flag_set(bus, Flag::I, true),
            0xA1 => self.i_call_table(bus, 10),
            0xA2 => self.i_absolute_bit_set(bus, 5, true),
            0xA3 => self.i_branch_bit(bus, 5, true),
            0xA4 => self.i_direct_read(bus, Alu::Sbc, Target::A),
            0xA5 => self.i_absolute_read(bus, Alu::Sbc, Target::A),
            0xA6 => self.i_indirect_x_read(bus, Alu::Sbc),
            0xA7 => self.i_indexed_indirect_read(bus, Alu::Sbc, Index::X),
            0xA8 => self.i_immediate_read(bus, Alu::Sbc, Target::A),
            0xA9 => self.i_direct_direct_modify(bus, Alu::Sbc),
            0xAA => self.i_absolute_bit_modify(bus, 5),
            0xAB => self.i_direct_modify(bus, Alu::Inc),
            0xAC => self.i_absolute_modify(bus, Alu::Inc),
            0xAD => self.i_immediate_read(bus, Alu::Cmp, Target::Y),
            0xAE => self.i_pull(bus, Target::A),
            0xAF => self.i_indirect_x_increment_write(bus, Target::A),
            0xB0 => { let take = self.cf(); self.i_branch(bus, take); }
            0xB1 => self.i_call_table(bus, 11),
            0xB2 => self.i_absolute_bit_set(bus, 5, false),
            0xB3 => self.i_branch_bit(bus, 5, false),
            0xB4 => self.i_direct_indexed_read(bus, Alu::Sbc, Target::A, Index::X),
            0xB5 => self.i_absolute_indexed_read(bus, Alu::Sbc, Index::X),
            0xB6 => self.i_absolute_indexed_read(bus, Alu::Sbc, Index::Y),
            0xB7 => self.i_indirect_indexed_read(bus, Alu::Sbc, Index::Y),
            0xB8 => self.i_direct_immediate_modify(bus, Alu::Sbc),
            0xB9 => self.i_indirect_x_write_indirect_y(bus, Alu::Sbc),
            0xBA => self.i_load_word(bus),
            0xBB => self.i_direct_indexed_modify(bus, Alu::Inc, Index::X),
            0xBC => self.i_implied_modify(bus, Alu::Inc, Target::A),
            0xBD => self.i_transfer(bus, Target::X, Target::SP),
            0xBE => self.i_decimal_adjust_sub(bus),
            0xBF => self.i_indirect_x_increment_read(bus),
            0xC0 => self.i_flag_set(bus, Flag::I, false),
            0xC1 => self.i_call_table(bus, 12),
            0xC2 => self.i_absolute_bit_set(bus, 6, true),
            0xC3 => self.i_branch_bit(bus, 6, true),
            0xC4 => self.i_direct_write(bus, Target::A),
            0xC5 => self.i_absolute_write(bus, Target::A),
            0xC6 => self.i_indirect_x_write(bus, Target::A),
            0xC7 => self.i_indexed_indirect_write(bus, Target::A, Index::X),
            0xC8 => self.i_immediate_read(bus, Alu::Cmp, Target::X),
            0xC9 => self.i_absolute_write(bus, Target::X),
            0xCA => self.i_absolute_bit_modify(bus, 6),
            0xCB => self.i_direct_write(bus, Target::Y),
            0xCC => self.i_absolute_write(bus, Target::Y),
            0xCD => self.i_immediate_read(bus, Alu::Ld, Target::X),
            0xCE => self.i_pull(bus, Target::X),
            0xCF => self.i_multiply(bus),
            0xD0 => { let take = !self.zf(); self.i_branch(bus, take); }
            0xD1 => self.i_call_table(bus, 13),
            0xD2 => self.i_absolute_bit_set(bus, 6, false),
            0xD3 => self.i_branch_bit(bus, 6, false),
            0xD4 => self.i_direct_indexed_write(bus, Target::A, Index::X),
            0xD5 => self.i_absolute_indexed_write(bus, Index::X),
            0xD6 => self.i_absolute_indexed_write(bus, Index::Y),
            0xD7 => self.i_indirect_indexed_write(bus, Target::A, Index::Y),
            0xD8 => self.i_direct_write(bus, Target::X),
            0xD9 => self.i_direct_indexed_write(bus, Target::X, Index::Y),
            0xDA => self.i_direct_write_word(bus),
            0xDB => self.i_direct_indexed_write(bus, Target::Y, Index::X),
            0xDC => self.i_implied_modify(bus, Alu::Dec, Target::Y),
            0xDD => self.i_transfer(bus, Target::Y, Target::A),
            0xDE => self.i_branch_not_direct_indexed(bus, Index::X),
            0xDF => self.i_decimal_adjust_add(bus),
            0xE0 => self.i_overflow_clear(bus),
            0xE1 => self.i_call_table(bus, 14),
            0xE2 => self.i_absolute_bit_set(bus, 7, true),
            0xE3 => self.i_branch_bit(bus, 7, true),
            0xE4 => self.i_direct_read(bus, Alu::Ld, Target::A),
            0xE5 => self.i_absolute_read(bus, Alu::Ld, Target::A),
            0xE6 => self.i_indirect_x_read(bus, Alu::Ld),
            0xE7 => self.i_indexed_indirect_read(bus, Alu::Ld, Index::X),
            0xE8 => self.i_immediate_read(bus, Alu::Ld, Target::A),
            0xE9 => self.i_absolute_read(bus, Alu::Ld, Target::X),
            0xEA => self.i_absolute_bit_modify(bus, 7),
            0xEB => self.i_direct_read(bus, Alu::Ld, Target::Y),
            0xEC => self.i_absolute_read(bus, Alu::Ld, Target::Y),
            0xED => self.i_complement_carry(bus),
            0xEE => self.i_pull(bus, Target::Y),
            0xEF => {
                // SLEEP: 7 cycles = opcode fetch + 3x (read PC, idle).
                for _ in 0..3 {
                    bus.read(self.pc);
                    bus.idle();
                }
                self.wait = true;
            }
            0xF0 => { let take = self.zf(); self.i_branch(bus, take); }
            0xF1 => self.i_call_table(bus, 15),
            0xF2 => self.i_absolute_bit_set(bus, 7, false),
            0xF3 => self.i_branch_bit(bus, 7, false),
            0xF4 => self.i_direct_indexed_read(bus, Alu::Ld, Target::A, Index::X),
            0xF5 => self.i_absolute_indexed_read(bus, Alu::Ld, Index::X),
            0xF6 => self.i_absolute_indexed_read(bus, Alu::Ld, Index::Y),
            0xF7 => self.i_indirect_indexed_read(bus, Alu::Ld, Index::Y),
            0xF8 => self.i_direct_read(bus, Alu::Ld, Target::X),
            0xF9 => self.i_direct_indexed_read(bus, Alu::Ld, Target::X, Index::Y),
            0xFA => self.i_direct_direct_write(bus),
            0xFB => self.i_direct_indexed_read(bus, Alu::Ld, Target::Y, Index::X),
            0xFC => self.i_implied_modify(bus, Alu::Inc, Target::Y),
            0xFD => self.i_transfer(bus, Target::A, Target::Y),
            0xFE => self.i_branch_not_y_decrement(bus),
            0xFF => {
                for _ in 0..3 {
                    bus.read(self.pc);
                    bus.idle();
                }
                self.stop = true;
            }
        }
    }
}

/// Which register a Target refers to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    A,
    X,
    Y,
    SP,
}

impl Target {
    fn get(self, s: &Spc) -> u8 {
        match self {
            Target::A => s.a,
            Target::X => s.x,
            Target::Y => s.y,
            Target::SP => s.sp,
        }
    }
    fn set(self, s: &mut Spc, v: u8) {
        match self {
            Target::A => s.a = v,
            Target::X => s.x = v,
            Target::Y => s.y = v,
            Target::SP => s.sp = v,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Index {
    X,
    Y,
}

impl Index {
    fn get(self, s: &Spc) -> u8 {
        match self {
            Index::X => s.x,
            Index::Y => s.y,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flag {
    C,
    I,
    P,
}

impl Flag {
    fn bit(self) -> u8 {
        match self {
            Flag::C => C,
            Flag::I => I,
            Flag::P => P,
        }
    }
}

