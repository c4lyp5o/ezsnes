//! SingleStepTests SPC700 vector runner.
//!
//! The fixture (`tests/data/sst_spc_sample.bin`, built by
//! `tools/sst_spc_to_bin.py`) holds a sample of the SingleStepTests SPC700
//! vectors covering all 256 opcodes. Each vector gives the register and memory
//! state before and after one instruction plus the exact bus cycle trace.
//!
//! Set `EZSNES_SPC_SST=<file>` to run a larger fixture.

use ezsnes::spc700::{Spc, SpcBus};
use std::collections::HashMap;

struct Recorder {
    mem: HashMap<u16, u8>,
    trace: Vec<(u16, u8, u8)>,
    cycles: u64,
    /// Last address on the bus (for idle cycles the trace records the address
    /// read? No — SPC700 SST records wait cycles with null address).
    last: u16,
}

impl SpcBus for Recorder {
    fn read(&mut self, addr: u16) -> u8 {
        let v = *self.mem.get(&addr).unwrap_or(&0);
        self.trace.push((addr, 0, v));
        self.last = addr;
        self.cycles += 1;
        v
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.mem.insert(addr, value);
        self.trace.push((addr, 1, value));
        self.last = addr;
        self.cycles += 1;
    }
    fn idle(&mut self) {
        self.trace.push((0xFFFF, 2, 0xFF));
        self.cycles += 1;
    }
    fn cycles(&self) -> u64 {
        self.cycles
    }
}

struct Case {
    op: u8,
    init: State,
    init_ram: Vec<(u16, u8)>,
    fin: State,
    fin_ram: Vec<(u16, u8)>,
    cycles: Vec<(u16, u8, u8)>,
}

#[derive(Clone, Copy, Default)]
struct State {
    pc: u16,
    a: u8,
    x: u8,
    y: u8,
    sp: u8,
    psw: u8,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> u8 {
        let v = self.data[self.at];
        self.at += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_le_bytes([self.data[self.at], self.data[self.at + 1]]);
        self.at += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes([
            self.data[self.at],
            self.data[self.at + 1],
            self.data[self.at + 2],
            self.data[self.at + 3],
        ]);
        self.at += 4;
        v
    }
    fn state(&mut self) -> State {
        State { pc: self.u16(), a: self.u8(), x: self.u8(), y: self.u8(), sp: self.u8(), psw: self.u8() }
    }
    fn ram(&mut self) -> Vec<(u16, u8)> {
        let n = self.u16() as usize;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            let a = self.u16();
            let d = self.u8();
            v.push((a, d));
        }
        v
    }
    fn cycles(&mut self) -> Vec<(u16, u8, u8)> {
        let n = self.u16() as usize;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            let a = self.u16();
            let k = self.u8();
            let d = self.u8();
            v.push((a, k, d));
        }
        v
    }
}

fn load(path: &str) -> Vec<Case> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    assert_eq!(&data[..7], b"EZSPC1\0", "bad fixture magic");
    let mut r = Reader { data: &data, at: 7 };
    let count = r.u32() as usize;
    let mut cases = Vec::with_capacity(count);
    for _ in 0..count {
        let op = r.u8();
        let init = r.state();
        let init_ram = r.ram();
        let fin = r.state();
        let fin_ram = r.ram();
        let cycles = r.cycles();
        cases.push(Case { op, init, init_ram, fin, fin_ram, cycles });
    }
    cases
}

fn run_case(c: &Case) -> Result<(), String> {
    let mut bus = Recorder { mem: HashMap::new(), trace: Vec::new(), cycles: 0, last: 0 };
    for &(a, v) in &c.init_ram {
        bus.mem.insert(a, v);
    }
    let mut cpu = Spc::new();
    cpu.pc = c.init.pc;
    cpu.a = c.init.a;
    cpu.x = c.init.x;
    cpu.y = c.init.y;
    cpu.sp = c.init.sp;
    cpu.psw = c.init.psw;
    cpu.step(&mut bus);

    let mut errs = Vec::new();
    if cpu.pc != c.fin.pc {
        errs.push(format!("pc {:04X} want {:04X}", cpu.pc, c.fin.pc));
    }
    if cpu.a != c.fin.a {
        errs.push(format!("a {:02X} want {:02X}", cpu.a, c.fin.a));
    }
    if cpu.x != c.fin.x {
        errs.push(format!("x {:02X} want {:02X}", cpu.x, c.fin.x));
    }
    if cpu.y != c.fin.y {
        errs.push(format!("y {:02X} want {:02X}", cpu.y, c.fin.y));
    }
    if cpu.sp != c.fin.sp {
        errs.push(format!("sp {:02X} want {:02X}", cpu.sp, c.fin.sp));
    }
    if cpu.psw != c.fin.psw {
        errs.push(format!("psw {:02X} want {:02X}", cpu.psw, c.fin.psw));
    }
    for &(a, want) in &c.fin_ram {
        let got = *bus.mem.get(&a).unwrap_or(&0);
        if got != want {
            errs.push(format!("ram[{a:04X}] {got:02X} want {want:02X}"));
        }
    }
    let mut cyc_ok = bus.trace.len() == c.cycles.len();
    if cyc_ok {
        for (got, want) in bus.trace.iter().zip(&c.cycles) {
            let kind_ok = got.1 == want.1;
            let addr_ok = want.1 == 2 || got.0 == want.0;
            let val_ok = want.1 == 2 || (want.1 == 0 && want.2 == 0xFF) || got.2 == want.2;
            if !kind_ok || !addr_ok || !val_ok {
                cyc_ok = false;
                break;
            }
        }
    }
    if !cyc_ok {
        let show = |t: &(u16, u8, u8)| format!("{:04X}/{}/{:02X}", t.0, t.1, t.2);
        let mut detail = Vec::new();
        for i in 0..bus.trace.len().max(c.cycles.len()) {
            let g = bus.trace.get(i).map(show).unwrap_or_else(|| "-".into());
            let w = c.cycles.get(i).map(show).unwrap_or_else(|| "-".into());
            detail.push(format!("{i}:{g}/{w}"));
        }
        errs.push(format!(
            "cycles {} vs {} [{}]",
            bus.trace.len(),
            c.cycles.len(),
            detail.join(" ")
        ));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

#[test]
fn sst_spc_sample_vectors() {
    let path = std::env::var("EZSNES_SPC_SST")
        .unwrap_or_else(|_| "tests/data/sst_spc_sample.bin".into());
    let cases = load(&path);
    assert!(!cases.is_empty());
    let mut failed = 0;
    let mut by_op: std::collections::BTreeMap<u8, (usize, usize, String)> =
        std::collections::BTreeMap::new();
    for (ci, c) in cases.iter().enumerate() {
        let e = by_op.entry(c.op).or_insert((0, 0, String::new()));
        e.0 += 1;
        if let Err(msg) = run_case(c) {
            e.1 += 1;
            if e.2.is_empty() {
                e.2 = format!("[case {ci}] {msg}");
            }
        }
    }
    for (&op, (total, bad, msg)) in &by_op {
        if *bad > 0 {
            failed += bad;
            eprintln!("op {op:02X}: {bad}/{total} failed: {msg}");
        }
    }
    eprintln!("sst-spc: {} cases, {failed} failed", cases.len());
    assert_eq!(failed, 0, "{failed} of {} vectors failed", cases.len());
}
