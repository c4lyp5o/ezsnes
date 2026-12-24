//! SingleStepTests 65816 vector runner.
//!
//! The fixture (`tests/data/sst_sample.bin`, built by `tools/sst_to_bin.py`)
//! holds a sample of the SingleStepTests 65816 vectors covering all 256
//! opcodes in native and emulation mode. Each vector gives the register and
//! memory state before and after one instruction and the exact bus cycle
//! trace. This test runs every vector and checks registers, memory and the
//! bus trace.
//!
//! Set `EZSNES_SST=<file>` to run a larger fixture.

use ezsnes::cpu::{Bus, Cpu};
use std::collections::HashMap;

struct Recorder {
    mem: HashMap<u32, u8>,
    /// (addr, kind: 0 read / 1 write, value)
    trace: Vec<(u32, u8, u8)>,
    /// The last address put on the bus (MAR). SST records internal cycles as
    /// reads at this address with an unknown value.
    mar: u32,
}

impl Bus for Recorder {
    fn read(&mut self, addr: u32) -> u8 {
        let v = *self.mem.get(&addr).unwrap_or(&0);
        self.mar = addr;
        self.trace.push((addr, 0, v));
        v
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.mem.insert(addr, value);
        self.mar = addr;
        self.trace.push((addr, 1, value));
    }
    fn idle(&mut self) {
        self.trace.push((self.mar, 2, 0xFF));
    }
}

struct Case {
    op: u8,
    mode: u8,
    init: State,
    init_ram: Vec<(u32, u8)>,
    fin: State,
    fin_ram: Vec<(u32, u8)>,
    cycles: Vec<(u32, u8, u8)>,
}

#[derive(Clone, Copy, Default)]
struct State {
    pc: u16,
    s: u16,
    p: u8,
    a: u16,
    x: u16,
    y: u16,
    dbr: u8,
    d: u16,
    pbr: u8,
    e: u8,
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
        State {
            pc: self.u16(),
            s: self.u16(),
            p: self.u8(),
            a: self.u16(),
            x: self.u16(),
            y: self.u16(),
            dbr: self.u8(),
            d: self.u16(),
            pbr: self.u8(),
            e: self.u8(),
        }
    }
    fn ram(&mut self) -> Vec<(u32, u8)> {
        let n = self.u16() as usize;
        (0..n).map(|_| (self.u32(), self.u8())).collect()
    }
}

fn load(path: &str) -> Vec<Case> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    assert_eq!(&data[..8], b"EZSST1\0\0");
    let mut r = Reader { data: &data, at: 8 };
    let n = r.u32() as usize;
    let mut cases = Vec::with_capacity(n);
    for _ in 0..n {
        let op = r.u8();
        let mode = r.u8();
        let init = r.state();
        let init_ram = r.ram();
        let fin = r.state();
        let fin_ram = r.ram();
        let cn = r.u16() as usize;
        let mut cycles = Vec::with_capacity(cn);
        for _ in 0..cn {
            let addr = r.u32();
            let kind = r.u8();
            let val = r.u8();
            cycles.push((addr, kind, val));
        }
        cases.push(Case { op, mode, init, init_ram, fin, fin_ram, cycles });
    }
    cases
}

fn run_case(c: &Case) -> Result<(), String> {
    let mut bus = Recorder { mem: HashMap::new(), trace: Vec::new(), mar: 0 };
    for &(addr, val) in &c.init_ram {
        bus.mem.insert(addr, val);
    }
    let mut cpu = Cpu::new();
    cpu.reset_pending = false;
    cpu.e = c.init.e != 0;
    cpu.p = c.init.p;
    cpu.c = c.init.a;
    cpu.x = c.init.x;
    cpu.y = c.init.y;
    cpu.s = c.init.s;
    cpu.d = c.init.d;
    cpu.dbr = c.init.dbr;
    cpu.pbr = c.init.pbr;
    cpu.pc = c.init.pc;

    cpu.step(&mut bus);

    let f = c.fin;
    let mut errs = Vec::new();
    let mut chk = |name: &str, got: u32, want: u32| {
        if got != want {
            errs.push(format!("{name}: got {got:04X}, want {want:04X}"));
        }
    };
    chk("pc", cpu.pc as u32, f.pc as u32);
    chk("s", cpu.s as u32, f.s as u32);
    chk("p", cpu.p as u32, f.p as u32);
    chk("a", cpu.c as u32, f.a as u32);
    chk("x", cpu.x as u32, f.x as u32);
    chk("y", cpu.y as u32, f.y as u32);
    chk("d", cpu.d as u32, f.d as u32);
    chk("dbr", cpu.dbr as u32, f.dbr as u32);
    chk("pbr", cpu.pbr as u32, f.pbr as u32);
    chk("e", cpu.e as u32, f.e as u32);
    for &(addr, val) in &c.fin_ram {
        let got = *bus.mem.get(&addr).unwrap_or(&0);
        if got != val {
            errs.push(format!("mem[{addr:06X}]: got {got:02X}, want {val:02X}"));
        }
    }
    let mut cyc_ok = bus.trace.len() == c.cycles.len();
    if cyc_ok {
        for (got, want) in bus.trace.iter().zip(&c.cycles) {
            let kind_ok = got.1 == want.1;
            let addr_ok = want.1 == 2 || got.0 == want.0;
            let val_ok = want.1 == 2 || (want.2 == 0xFF && want.1 == 0) || got.2 == want.2;
            if !kind_ok || !addr_ok || !val_ok {
                cyc_ok = false;
                break;
            }
        }
    }
    if !cyc_ok {
        let show = |t: &(u32, u8, u8)| format!("{:06X}/{}/{:02X}", t.0, t.1, t.2);
        let mut detail = Vec::new();
        for i in 0..bus.trace.len().max(c.cycles.len()) {
            let g = bus.trace.get(i).map(show).unwrap_or_else(|| "-".into());
            let w = c.cycles.get(i).map(show).unwrap_or_else(|| "-".into());
            let bad = match (bus.trace.get(i), c.cycles.get(i)) {
                (Some(g), Some(w)) => {
                    g.1 != w.1
                        || (w.1 != 2 && g.0 != w.0)
                        || (w.1 != 2 && !(w.2 == 0xFF && w.1 == 0) && g.2 != w.2)
                }
                _ => true,
            };
            detail.push(format!("{i}:{g}{}{w}", if bad { "!=" } else { "==" }));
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
fn sst_sample_vectors() {
    let path = std::env::var("EZSNES_SST").unwrap_or_else(|_| "tests/data/sst_sample.bin".into());
    let cases = load(&path);
    assert!(!cases.is_empty());
    let mut failed = 0;
    let mut by_op: std::collections::BTreeMap<(u8, u8), (usize, usize, String)> =
        std::collections::BTreeMap::new();
    for (ci, c) in cases.iter().enumerate() {
        let e = by_op.entry((c.op, c.mode)).or_insert((0, 0, String::new()));
        e.0 += 1;
        if let Err(msg) = run_case(c) {
            e.1 += 1;
            if e.2.is_empty() {
                e.2 = format!("[case {ci}] {msg}");
            }
        }
    }
    for (&(op, mode), (total, bad, msg)) in &by_op {
        if *bad > 0 {
            failed += bad;
            if failed <= 60 || std::env::var("EZSNES_SST_TRACE").is_ok() {
                eprintln!(
                    "op {:02X} {}: {bad}/{total} failed: {msg}",
                    op,
                    if mode == 0 { "native" } else { "emulation" }
                );
            }
        }
    }
    eprintln!("sst: {} cases, {failed} failed", cases.len());
    assert_eq!(failed, 0, "{failed} of {} vectors failed", cases.len());
}
