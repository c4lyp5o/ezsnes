//! The SNES Audio Processing Unit: the SPC700's 64K memory space, its I/O
//! ports ($F0-$FF), the three timers, the DSP register file and the boot ROM.
//!
//! The sound itself is made in [`crate::dsp`], which is brought up to the
//! current cycle whenever the SPC700 uses its registers.

use crate::dsp::Dsp;
use crate::spc700::{Spc, SpcBus};

/// The 64-byte IPL boot ROM, exactly as on the S-SMP (nocash disassembly).
/// It zero-fills RAM, reports $AA/$BB to the main CPU on ports 0/1, waits for
/// a kick on port 0, then accepts a block upload into port 0/1/2/3.
pub const IPL_ROM: [u8; 64] = [
    0xCD, 0xEF, 0xBD, 0xE8, 0x00, 0xC6, 0x1D, 0xD0, 0xFC, 0x8F, 0xAA, 0xF4, 0x8F, 0xBB, 0xF5, 0x78,
    0xCC, 0xF4, 0xD0, 0xFB, 0x2F, 0x19, 0xEB, 0xF4, 0xD0, 0xFC, 0x7E, 0xF4, 0xD0, 0x0B, 0xE4, 0xF5,
    0xCB, 0xF4, 0xD7, 0x00, 0xFC, 0xD0, 0xF3, 0xAB, 0x01, 0x10, 0xEF, 0x7E, 0xF4, 0x10, 0xEB, 0xBA,
    0xF6, 0xDA, 0x00, 0xBA, 0xF4, 0xC4, 0xF4, 0xDD, 0x5D, 0xD0, 0xDB, 0x1F, 0x00, 0x00, 0xC0, 0xFF,
];

/// SPC700 clock cycles per 8 kHz timer tick (1.024 MHz / 128) and per 64 kHz
/// tick (1.024 MHz / 16).
const TICK_8K: u64 = 128;
const TICK_64K: u64 = 16;

pub struct Apu {
    /// 64K SPC700 address space (RAM; I/O and the boot ROM are overlaid).
    pub ram: Box<[u8; 0x10000]>,
    pub spc: Spc,
    /// CONTROL ($F1): bit 7 boot ROM at FFC0, bits 0-2 timer enables.
    pub control: u8,
    /// DSP address register ($F2) and the S-DSP.
    pub dsp_addr: u8,
    pub dsp: Dsp,
    /// TnDIV dividers, reload values and 4-bit outputs.
    pub timer_div: [u8; 3],
    pub timer_reload: [u8; 3],
    pub timer_out: [u8; 3],
    /// Cycles accumulated toward each timer's next base tick.
    pub timer_accum: [u64; 3],
    /// Main-CPU-written port values, as read by the SPC700 on $F4-$F7.
    pub cpu_to_apu: [u8; 4],
    /// SPC700-written port values, as read by the main CPU on $2140-$2143.
    pub apu_to_cpu: [u8; 4],
    /// AUXIO4/5 storage ($F8/$F9).
    pub aux: [u8; 2],
    /// Bus cycles elapsed on the SPC700 bus (used by the core to time steps).
    pub bus_cycles: u64,
    /// SPC700 cycles run so far (what the machine clocks against).
    pub cycles: u64,
    /// Cycles accumulated toward the next DSP sample (one per 32 SPC cycles).
    pub dsp_accum: u64,
    /// Signed SPC cycle budget: the caller adds cycles, instructions consume
    /// them by whole instructions. Negative means the last instruction
    /// overran its budget and the next call pays the difference back.
    pub spc_pending: i64,
    /// The bus cycle the budget reaches, and whether the instruction being
    /// run touched a port after that. Only used within `run_cycles`.
    limit: u64,
    late: bool,
    /// The bus cycle up to which `dsp_accum` counts.
    counted: u64,
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

impl Apu {
    pub fn new() -> Self {
        let mut apu = Apu {
            ram: Box::new([0u8; 0x10000]),
            spc: Spc::new(),
            control: 0,
            dsp_addr: 0,
            dsp: Dsp::new(),
            timer_div: [0; 3],
            timer_reload: [0xFF; 3],
            timer_out: [0; 3],
            timer_accum: [0; 3],
            cpu_to_apu: [0; 4],
            apu_to_cpu: [0; 4],
            aux: [0xFF; 2],
            bus_cycles: 0,
            cycles: 0,
            dsp_accum: 0,
            spc_pending: 0,
            limit: u64::MAX,
            late: false,
            counted: 0,
        };
        apu.reset();
        apu
    }

    /// Power/reset: the SPC700 starts at the IPL boot ROM, which is mapped at
    /// FFC0-FFFF from power on (CONTROL bit 7 set).
    pub fn reset(&mut self) {
        self.control = 0x80;
        self.dsp_addr = 0;
        self.timer_div = [0; 3];
        self.timer_reload = [0xFF; 3];
        self.timer_out = [0; 3];
        self.timer_accum = [0; 3];
        self.cpu_to_apu = [0; 4];
        self.apu_to_cpu = [0; 4];
        self.aux = [0xFF; 2];
        self.bus_cycles = 0;
        self.counted = 0;
        self.cycles = 0;
        self.dsp_accum = 0;
        self.spc_pending = 0;
        self.spc.power();
        self.spc.pc = 0xFFC0; // IPL entry point
        self.dsp.power(true);
    }

    /// True once the IPL handshake is done (ports 0/1 read $AA/$BB).
    pub fn ready(&self) -> bool {
        self.apu_to_cpu[0] == 0xAA && self.apu_to_cpu[1] == 0xBB
    }

    /// Run the SPC700 for a budget of `spc_cycles` clock cycles. Each step
    /// executes one instruction (which consumes several cycles) until the
    /// budget is spent; unused cycles carry over is not needed because the
    /// machine keeps its own fractional accumulator.
    ///
    /// Splitting a budget over several calls gives the same result as one
    /// call, so the machine can let cycles pile up and run them in one go.
    ///
    /// The main CPU sees the ports change at the right cycle, and the SPC700
    /// too: an instruction that would touch one after the budget ends is
    /// undone, and runs when there is enough. Sound drivers that take data
    /// without a handshake per byte (Tales of Phantasia) depend on it.
    pub fn run_cycles(&mut self, spc_cycles: u64) {
        // The budget is carried as a signed balance so whole-instruction
        // overshoot is repaid on the next call instead of lost (as in the
        // machine's per-65816-instruction calls, where it used to inflate
        // the SPC700 clock several times over).
        self.spc_pending += spc_cycles as i64;
        if self.spc_pending <= 0 {
            return;
        }
        // Take the CPU out so the memory/bus half can be lent to it.
        let mut spc = std::mem::take(&mut self.spc);
        while self.spc_pending > 0 {
            // No instruction takes longer than 12 cycles, so most need no
            // way back.
            let before = (self.spc_pending < 12).then(|| (spc.clone(), self.bus_cycles, self.timer_out));
            if before.is_some() {
                self.limit = self.bus_cycles + self.spc_pending as u64;
            }
            let used = spc.step(self) as u64;
            if let Some(before) = before {
                self.limit = u64::MAX;
                if std::mem::take(&mut self.late) {
                    (spc, self.bus_cycles, self.timer_out) = before;
                    break;
                }
            }
            let n = used.max(1);
            self.spc_pending -= n as i64;
            self.cycles += n;
            self.clock_timers(n);
            self.dsp_accum += n;
            self.counted = self.bus_cycles;
            while self.dsp_accum >= 32 {
                self.dsp_accum -= 32;
                self.dsp.sample(&mut self.ram);
            }
        }
        self.spc = spc;
    }

    #[inline]
    fn clock_timers(&mut self, cycles: u64) {
        if self.control & 7 == 0 {
            return;
        }
        for i in 0..3 {
            if self.control & (1 << i) == 0 {
                continue;
            }
            let base = if i == 2 { TICK_64K } else { TICK_8K };
            self.timer_accum[i] += cycles;
            while self.timer_accum[i] >= base {
                self.timer_accum[i] -= base;
                // The divider counts up to TnDIV, where 0 means 256.
                self.timer_div[i] = self.timer_div[i].wrapping_add(1);
                if self.timer_div[i] == self.timer_reload[i] {
                    self.timer_div[i] = 0;
                    self.timer_out[i] = self.timer_out[i].wrapping_add(1);
                }
            }
        }
    }

    /// Take the samples the DSP produced since the last call (interleaved
    /// left, right, i16).
    pub fn drain_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.dsp.samples)
    }

    /// Move the samples into `out`, leaving the DSP's own buffer (and its
    /// capacity) in place. The per-frame alternative to `drain_samples`:
    /// no allocation, no regrowth every frame.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        out.extend_from_slice(&self.dsp.samples);
        self.dsp.samples.clear();
    }

    /// Bring the DSP up to this very cycle of the current instruction.
    pub fn sync_dsp(&mut self) {
        let now = self.dsp_accum + (self.bus_cycles - self.counted);
        self.dsp.run_to(&mut self.ram, now as u32);
    }

    /// An instruction that uses the DSP's register can go on to a port, up to
    /// two cycles later. Then it may have to be undone, which the DSP cannot:
    /// true if there is no time for that, and it has to wait.
    fn dsp_waits(&mut self) -> bool {
        let waits = self.bus_cycles + 2 > self.limit;
        self.late |= waits;
        if !waits {
            self.sync_dsp();
        }
        waits
    }
}

impl SpcBus for Apu {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        self.bus_cycles += 1;
        // Plain RAM, which is nearly every access: not $00Fx, not the IPL.
        if addr & 0xFFF0 != 0x00F0 && addr < 0xFFC0 {
            return self.ram[addr as usize];
        }
        match addr {
            0x00F2 => self.dsp_addr,
            0x00F3 => {
                self.dsp_waits();
                self.dsp.read(self.dsp_addr)
            }
            0x00F4..=0x00F7 => {
                self.late |= self.bus_cycles > self.limit;
                self.cpu_to_apu[(addr - 0x00F4) as usize]
            }
            0x00F8 | 0x00F9 => self.aux[(addr - 0x00F8) as usize],
            0x00FD..=0x00FF => {
                let i = (addr - 0x00FD) as usize;
                let v = self.timer_out[i];
                self.timer_out[i] = 0;
                v & 0x0F
            }
            0x00F0 | 0x00F1 => 0,
            0xFFC0..=0xFFFF if self.control & 0x80 != 0 => {
                IPL_ROM[(addr - 0xFFC0) as usize]
            }
            _ => self.ram[addr as usize],
        }
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.bus_cycles += 1;
        if addr & 0xFFF0 != 0x00F0 {
            // Star Fox renews its samples while they play. Below $0200 are
            // variables and the stack, written far more often. An instruction
            // that is late already will be undone.
            if addr >= 0x0200 && !self.late {
                self.sync_dsp();
            }
            self.ram[addr as usize] = value;
            return;
        }
        match addr {
            0x00F0 => {}
            // Both the ports and CONTROL, which can clear them.
            0x00F1 | 0x00F4..=0x00F7 if self.bus_cycles > self.limit => self.late = true,
            0x00F1 => {
                // CONTROL: bit 4 clears the CPU->APU ports 0 and 1, bit 5
                // ports 2 and 3; bits 0-2 enable
                // timer 0-2; bit 7 maps the boot ROM at FFC0.
                let was = self.control;
                self.control = value & !0x30;
                if value & 0x10 != 0 {
                    self.cpu_to_apu[..2].fill(0);
                }
                if value & 0x20 != 0 {
                    self.cpu_to_apu[2..].fill(0);
                }
                for i in 0..3 {
                    let now = value & (1 << i) != 0;
                    let before = was & (1 << i) != 0;
                    if now && !before {
                        self.timer_out[i] = 0;
                        self.timer_div[i] = 0;
                        self.timer_accum[i] = 0;
                    }
                }
            }
            0x00F2 => self.dsp_addr = value,
            // $80-$FF only mirror the registers for reading.
            0x00F3 if self.dsp_addr & 0x80 != 0 => {}
            0x00F3 => {
                if !self.dsp_waits() {
                    self.dsp.write(self.dsp_addr, value);
                }
            }
            0x00F4..=0x00F7 => self.apu_to_cpu[(addr - 0x00F4) as usize] = value,
            0x00F8 | 0x00F9 => self.aux[(addr - 0x00F8) as usize] = value,
            0x00FA..=0x00FC => {
                let i = (addr - 0x00FA) as usize;
                self.timer_reload[i] = value;
            }
            0x00FD..=0x00FF => {}
            _ => self.ram[addr as usize] = value,
        }
    }

    fn idle(&mut self) {
        self.bus_cycles += 1;
    }

    #[allow(clippy::misnamed_getters)]
    fn cycles(&self) -> u64 {
        // The core asks for the bus cycle count (each read/write/idle call).
        self.bus_cycles
    }
}

// --- save states ---------------------------------------------------------

impl Apu {
    pub fn save(&self, w: &mut crate::state::Writer) {
        w.bytes(&self.ram[..]);
        // SPC700 registers and counters.
        w.u16(self.spc.pc);
        w.u8(self.spc.a);
        w.u8(self.spc.x);
        w.u8(self.spc.y);
        w.u8(self.spc.sp);
        w.u8(self.spc.psw);
        w.bool(self.spc.wait);
        w.bool(self.spc.stop);
        w.u64(self.spc.cycles);
        w.u8(self.control);
        w.u8(self.dsp_addr);
        self.dsp.save(w);
        w.bytes(&self.timer_div);
        w.bytes(&self.timer_reload);
        w.bytes(&self.timer_out);
        for a in self.timer_accum {
            w.u64(a);
        }
        w.bytes(&self.cpu_to_apu);
        w.bytes(&self.apu_to_cpu);
        w.bytes(&self.aux);
        w.u64(self.bus_cycles);
        w.u64(self.cycles);
        w.u64(self.dsp_accum);
        w.u64(self.spc_pending as u64);
    }

    pub fn load(&mut self, r: &mut crate::state::Reader) -> Result<(), String> {
        self.ram.copy_from_slice(r.bytes(0x10000)?);
        self.spc.pc = r.u16()?;
        self.spc.a = r.u8()?;
        self.spc.x = r.u8()?;
        self.spc.y = r.u8()?;
        self.spc.sp = r.u8()?;
        self.spc.psw = r.u8()?;
        self.spc.wait = r.bool()?;
        self.spc.stop = r.bool()?;
        self.spc.cycles = r.u64()?;
        self.control = r.u8()?;
        self.dsp_addr = r.u8()?;
        self.dsp.load(r)?;
        self.timer_div.copy_from_slice(r.bytes(3)?);
        self.timer_reload.copy_from_slice(r.bytes(3)?);
        self.timer_out.copy_from_slice(r.bytes(3)?);
        for a in self.timer_accum.iter_mut() {
            *a = r.u64()?;
        }
        self.cpu_to_apu.copy_from_slice(r.bytes(4)?);
        self.apu_to_cpu.copy_from_slice(r.bytes(4)?);
        self.aux.copy_from_slice(r.bytes(2)?);
        self.bus_cycles = r.u64()?;
        self.cycles = r.u64()?;
        self.dsp_accum = r.u64()?;
        self.spc_pending = r.u64()? as i64;
        self.counted = self.bus_cycles;
        self.dsp.ticks = self.dsp_accum as u32;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipl_boot_signals_ready() {
        let mut apu = Apu::new();
        // The boot ROM needs a few hundred cycles to zero-fill and post $AA/$BB.
        apu.run_cycles(4000);
        assert!(apu.ready(), "IPL should post AA/BB on ports 0/1");
        // RAM below 0xF0 has been zero-filled by the IPL.
        assert_eq!(apu.ram[1], 0);
    }

    #[test]
    fn timer_counts_and_resets_on_read() {
        let mut apu = Apu::new();
        apu.control = 0x01; // enable timer 0
        apu.timer_reload[0] = 0x01;
        let mut ticks = 0u32;
        let mut prev = apu.timer_out[0];
        for _ in 0..200 {
            apu.clock_timers(TICK_8K);
            if apu.timer_out[0] != prev {
                ticks += 1;
                prev = apu.timer_out[0];
            }
        }
        assert_eq!(ticks, 200, "TnDIV=1 ticks at the base rate");
        let v = apu.read(0x00FD);
        assert_eq!(apu.timer_out[0], 0, "reading T0OUT resets it");
        assert!(v <= 0x0F);
    }

    #[test]
    fn a_running_timer_starts_from_zero_and_clears_its_ports() {
        let mut apu = Apu::new();
        apu.write(0xFA, 10);
        apu.write(0xF1, 0x01);
        apu.clock_timers(TICK_8K * 9);
        assert_eq!(apu.read(0xFD), 0);
        apu.clock_timers(TICK_8K);
        assert_eq!(apu.read(0xFD), 1);
        // CONTROL bits 4 and 5 each clear one pair of input ports.
        apu.cpu_to_apu = [1, 2, 3, 4];
        apu.write(0xF1, 0x11);
        assert_eq!(apu.cpu_to_apu, [0, 0, 3, 4]);
        apu.write(0xF1, 0x21);
        assert_eq!(apu.cpu_to_apu, [0; 4]);
    }

    /// The other side sees a port change at the cycle of the write, and the
    /// SPC700 what the port holds at the cycle of its read.
    #[test]
    fn port_accesses_happen_at_their_own_cycle() {
        let mut apu = Apu::new();
        apu.ram[0x200..0x209].copy_from_slice(&[0x8F, 0x5A, 0xF4, 0xE4, 0xF5, 0xFA, 0xFD, 0xF6, 0x00]);
        apu.spc.pc = 0x200;
        apu.timer_out[0] = 3;
        // MOV $F4, #$5A: written in its fifth cycle.
        apu.run_cycles(4);
        assert_eq!((apu.apu_to_cpu[0], apu.spc.pc), (0, 0x200));
        apu.run_cycles(1);
        assert_eq!((apu.apu_to_cpu[0], apu.spc.pc), (0x5A, 0x203));
        // MOV A, $F5: read in its third.
        apu.run_cycles(2);
        apu.cpu_to_apu[1] = 7;
        apu.run_cycles(1);
        assert_eq!(apu.spc.a, 7);
        // MOV $F6, $FD: reading the timer clears it, but only once it counts.
        apu.run_cycles(3);
        assert_eq!((apu.timer_out[0], apu.apu_to_cpu[2]), (3, 0));
        apu.run_cycles(2);
        assert_eq!((apu.timer_out[0], apu.apu_to_cpu[2]), (0, 3));
    }

    #[test]
    fn the_dsp_is_up_to_date_when_it_is_used() {
        let mut apu = Apu::new();
        apu.run_cycles(4000);
        apu.sync_dsp();
        let ticks = apu.dsp.ticks;
        apu.write(0xF2, 0x0C);
        apu.write(0xF3, 0x55);
        assert_eq!(apu.dsp.ticks, ticks + 2, "up to the cycle of the write");
        assert_eq!(apu.read(0xF3), 0x55);
        assert_eq!(apu.dsp.ticks, ticks + 3);
        // The upper half only reads.
        apu.write(0xF2, 0x8C);
        apu.write(0xF3, 0x11);
        assert_eq!(apu.read(0xF3), 0x55);
        // It reads samples and echo from memory, but not where the variables are.
        let ticks = apu.dsp.ticks;
        apu.write(0x0150, 1);
        assert_eq!(apu.dsp.ticks, ticks);
        apu.write(0xFE00, 1);
        assert_eq!(apu.dsp.ticks, ticks + 2);
        apu.late = true;
        apu.write(0xFE00, 2);
        assert_eq!(apu.dsp.ticks, ticks + 2);
        apu.late = false;
        // Too close to the end of the budget: later, and nothing happens yet.
        apu.write(0xF2, 0x0C);
        apu.limit = apu.bus_cycles + 2;
        let ticks = apu.dsp.ticks;
        apu.write(0xF3, 0x22);
        assert!(apu.late && apu.dsp.ticks == ticks);
        assert_eq!(apu.dsp.read(0x0C), 0x55);
    }
}
