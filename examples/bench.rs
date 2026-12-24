//! Frame-time benchmark on synthetic programs; no game ROM needed.
//!
//! `cargo run --release --example bench [FRAMES]` prints the best of five
//! runs for each workload.

use std::time::Instant;

use ezsnes::cartridge::Cartridge;
use ezsnes::machine::Machine;

/// xorshift64*: the same scene every time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u16 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u16
    }
}

/// A LoROM program: `rounds` passes over a table in WRAM with 8- and 16-bit
/// work and a subroutine call, then `wait`, forever.
fn rom(rounds: u16, wait: &[u8]) -> Vec<u8> {
    let [lo, hi] = rounds.to_le_bytes();
    let mut code = vec![
        0x78, 0x18, 0xFB, // SEI; CLC; XCE
        0xC2, 0x30, 0xA2, 0xFF, 0x1F, 0x9A, // REP #$30; LDX #$1FFF; TXS
        0xE2, 0x20, 0xA9, 0x80, 0x8D, 0x00, 0x42, // SEP #$20; NMI on
        0xA2, lo, hi, // main: LDX #rounds
        0xBD, 0x00, 0x04, 0x69, 0x13, // loop: LDA $0400,X; ADC #$13
        0x5D, 0x00, 0x08, 0x9D, 0x00, 0x04, // EOR $0800,X; STA $0400,X
        0xC2, 0x20, 0xA5, 0x10, 0x1A, 0x85, 0x10, 0xE2, 0x20, // 16-bit INC of $10
        0xBF, 0x00, 0x90, 0x01, 0x9F, 0x00, 0x20, 0x7E, // LDA $019000,X; STA $7E2000,X
        0x20, 0x80, 0x80, 0xCA, 0xD0, 0xDE, // JSR $8080; DEX; BNE loop
    ];
    code.extend(wait);
    code.extend([0x4C, 0x10, 0x80]); // JMP main
    let mut rom = vec![0u8; 0x40000];
    let mut random = Random(77);
    rom[0x8000..].fill_with(|| random.next() as u8);
    rom[..code.len()].copy_from_slice(&code);
    rom[0x80..0x86].copy_from_slice(&[0x48, 0x29, 0x0F, 0x68, 0xEA, 0x60]); // PHA..PLA; RTS
    rom[0x7F00..0x7F03].copy_from_slice(&[0xE6, 0x20, 0x40]); // NMI: INC $20; RTI
    rom[0x7FC0..0x7FC4].copy_from_slice(b"SNES");
    rom[0x7FD5] = 0x20;
    rom[0x7FEA..0x7FEC].copy_from_slice(&0xFF00u16.to_le_bytes());
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

/// Make it an SA-1 cartridge whose chip works through ROM, both RAMs and the
/// multiplier without a pause, or waits for the console.
fn add_sa1(rom: &mut [u8], busy: bool) {
    rom[0x7FD5..0x7FD9].copy_from_slice(&[0x23, 0x35, 8, 5]);
    // Start: chip at $C000, let it go, then the program at $8000.
    let start = [
        0xA9, 0x00, 0x8D, 0x03, 0x22, 0xA9, 0xC0, 0x8D, 0x04, 0x22, // LDA #; STA $2203/4
        0xA9, 0x80, 0x8D, 0x26, 0x22, 0x9C, 0x00, 0x22, 0x4C, 0x00, 0x80,
    ];
    rom[0x6000..0x6000 + start.len()].copy_from_slice(&start);
    rom[0x7FFC..0x7FFE].copy_from_slice(&0xE000u16.to_le_bytes());
    let mut chip = vec![0x18, 0xFB, 0xE2, 0x20, 0xC2, 0x10, 0xA9, 0xFF, 0x8D, 0x2A, 0x22, 0x9C, 0x50, 0x22];
    if busy {
        chip.extend([
            0xBF, 0x00, 0x00, 0xC1, 0x8D, 0x51, 0x22, // loop: LDA $C10000,X; STA $2251
            0x9F, 0x00, 0x10, 0x40, 0x8D, 0x54, 0x22, // STA $401000,X; STA $2254
            0xAD, 0x07, 0x23, 0x65, 0x10, 0x85, 0x10, // LDA $2307; ADC $10; STA $10
            0xE8, 0xD0, 0xE8, 0x80, 0xE6, // INX; BNE loop; BRA loop
        ]);
    } else {
        chip.extend([0xAD, 0x01, 0x23, 0x29, 0x0F, 0xF0, 0xF9]); // wait for a message
    }
    rom[0x4000..0x4000 + chip.len()].copy_from_slice(&chip);
}

/// Random tiles, colours and 128 sprites in `mode`, with BG1 scrolled on
/// every line by HDMA.
fn scene(m: &mut Machine, mode: u8) {
    let mut random = Random(9);
    m.wram.fill_with(|| random.next() as u8);
    m.ppu.vram.fill_with(|| if random.next().is_multiple_of(3) { 0 } else { random.next() });
    m.ppu.cgram.fill_with(|| random.next() & 0x7FFF);
    m.ppu.oam[..512].fill_with(|| random.next() as u8);
    let registers = [
        (0x2100, 0x0F), (0x2105, mode), (0x2107, 0x40), (0x2108, 0x48), (0x2109, 0x50),
        (0x210B, 0x20), (0x210C, 0x04), (0x212C, 0x17),
    ];
    for (reg, value) in registers {
        m.ppu.write_reg(reg, value);
    }
    for line in 0..224 {
        m.wram[0x1000 + line * 3..][..3].copy_from_slice(&[1, line as u8 * 2, 0]);
    }
    m.wram[0x1000 + 224 * 3] = 0;
    m.dma[1].dmap = 2;
    m.dma[1].bbad = 0x0D;
    m.dma[1].a1t = 0x1000;
    m.dma[1].a1b = 0x7E;
    m.hdma_enable = 2;
}

/// Eight looping voices with echo, and a driver that waits on timer 0.
fn music(m: &mut Machine) {
    let mut random = Random(5);
    m.apu.ram.fill_with(|| random.next() as u8);
    for v in 0..8 {
        let at = 0x2000 + v * 4;
        m.apu.ram[at..at + 4].copy_from_slice(&[0, 0x30 + v as u8, 0, 0x30 + v as u8]);
        for block in 0..28 {
            let last = if block == 27 { 3 } else { 0 };
            m.apu.ram[0x3000 + v * 256 + block * 9] = 0xA0 | (block as u8 & 3) << 2 | last;
        }
        let v = v as u8;
        let voice = [40, 50, random.next() as u8, 8 + v, v, 0x8F, 0x60, 0x7F];
        for (reg, value) in voice.into_iter().enumerate() {
            m.apu.dsp.write(v << 4 | reg as u8, value);
        }
    }
    let global = [
        (0x0C, 100), (0x1C, 100), (0x2C, 30), (0x3C, 30), (0x0D, 40), (0x4D, 0x0F), (0x5D, 0x20),
        (0x6D, 0x80), (0x7D, 4), (0x6C, 0), (0x0F, 60), (0x1F, 20), (0x4C, 0xFF),
    ];
    for (reg, value) in global {
        m.apu.dsp.write(reg, value);
    }
    let driver = [
        0x8F, 0x20, 0xFA, 0x8F, 0x01, 0xF1, // timer 0 on
        0xE4, 0xFD, 0xF0, 0xFC, // wait for a tick
        0xAB, 0x10, 0xCD, 0x40, // INC $10; MOV X,#$40
        0xF5, 0x00, 0x50, 0x60, 0x84, 0x11, 0xD4, 0x40, 0x1D, 0xD0, 0xF5, // table loop
        0xE4, 0xF4, 0xC4, 0xF5, 0x5F, 0x06, 0x02, // echo port 0; back to the wait
    ];
    m.apu.ram[0x200..0x200 + driver.len()].copy_from_slice(&driver);
    m.apu.control = 0;
    m.apu.spc.pc = 0x200;
}

fn main() {
    let frames: u32 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(60);
    let wai: &[u8] = &[0xCB];
    let poll: &[u8] = &[0xAD, 0x12, 0x42, 0x10, 0xFB, 0xAD, 0x12, 0x42, 0x30, 0xFB];
    let workloads: [(&str, u8, u16, &[u8]); 8] = [
        ("busy", 1, 0x200, &[]),
        ("wai", 1, 0x80, wai),
        ("poll", 1, 0x80, poll),
        ("mode7", 7, 0x100, wai),
        ("math", 1, 0x200, &[]),
        ("hires", 5, 0x200, &[]),
        ("sa1", 1, 0x200, &[]),
        ("sa1idl", 1, 0x200, &[]),
    ];
    for (name, mode, rounds, wait) in workloads {
        let mut image = rom(rounds, wait);
        if name.starts_with("sa1") {
            add_sa1(&mut image, name == "sa1");
        }
        let cart = Cartridge::from_image(&image).expect("the ROM is valid");
        let mut m = Machine::new(cart);
        m.reset();
        scene(&mut m, mode);
        music(&mut m);
        match name {
            "mode7" => (m.ppu.m7a, m.ppu.m7b, m.ppu.m7c, m.ppu.m7d) = (0x180, 0x40, -0x40, 0x180),
            "math" => {
                // Half-add BG3 on the sub screen, BG1/BG2 inside a window.
                let p = &mut m.ppu;
                (p.cgws, p.cgadsub, p.tm, p.ts) = (0x02, 0x43, 0x13, 0x04);
                (p.tmw, p.w12sel, p.wh) = (0x03, 0x22, [20, 200, 0, 0]);
            }
            "hires" => (m.ppu.tm, m.ppu.ts) = (0x11, 0x02),
            _ => {}
        }
        let mut best = f64::MAX;
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..frames {
                m.run_frame();
                m.apu.dsp.samples.clear();
            }
            best = best.min(start.elapsed().as_secs_f64() / frames as f64);
        }
        assert!(m.cpu.pc >= 0x8000, "{name}: the program ran away to {:04x}", m.cpu.pc);
        println!("{name:6} {:7.3} ms/frame {:6.0} fps", best * 1e3, 1.0 / best);
    }
}
