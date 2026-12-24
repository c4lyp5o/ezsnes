//! End-to-end audio test: load a BRR sample into APU RAM, key on voice 0 via
//! the DSP registers, run the machine, and check samples come out non-silent.

use ezsnes::cartridge::Cartridge;
use ezsnes::machine::Machine;

fn tiny_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    let mut code: Vec<u8> = Vec::new();
    let lda = |c: &mut Vec<u8>, v: u8| c.extend([0xA9, v]);
    let sta = |c: &mut Vec<u8>, a: u16| c.extend([0x8D, a as u8, (a >> 8) as u8]);
    // Display on so the frame path runs as usual; the CPU just spins.
    lda(&mut code, 0x0F); sta(&mut code, 0x2100);
    code.extend([0x80, 0xFE]);
    rom[..code.len()].copy_from_slice(&code);
    rom[0x7FC0..0x7FC4].copy_from_slice(b"SNES");
    rom[0x7FD5] = 0x20;
    rom[0x7FD6] = 0x07;
    rom[0x7FD9] = 0x33;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn dsp_produces_audio_through_the_machine() {
    let cart = Cartridge::from_image(&tiny_rom()).unwrap();
    let mut m = Machine::new(cart);
    m.reset();

    // Put a looping BRR sample in APU RAM at 0x0200 with its sample
    // directory entry at 0x0000 -> 0x0200.
    let ram = &mut m.apu.ram;
    ram[0x0000] = 0x00;
    ram[0x0001] = 0x02;
    ram[0x0200] = 0xC3; // header: scale 12, end, loop, filter 0
    for i in 0..4 {
        ram[0x0201 + i * 2] = 0x77;
        ram[0x0202 + i * 2] = 0x70;
    }

    // Program the DSP registers directly (what a sound driver would do).
    let d = &mut m.apu.dsp;
    d.write(0x5D, 0x00); // DIR
    d.write(0x04, 0x00); // V0SRCN
    d.write(0x05, 0xFF); // V0ADSR0
    d.write(0x06, 0xED); // V0ADSR1
    d.write(0x00, 0x7F); // V0VOLL
    d.write(0x01, 0x7F); // V0VOLR
    d.write(0x02, 0x00);
    d.write(0x03, 0x10); // pitch 0x1000 = 1.0
    d.write(0x0C, 0x7F); // MVOLL
    d.write(0x1C, 0x7F); // MVOLR
    d.write(0x6C, 0x00); // FLG: unmute
    d.write(0x4C, 0x01); // KON voice 0

    for _ in 0..20 {
        m.run_frame();
    }
    let samples = m.apu.drain_samples();
    assert!(!samples.is_empty(), "DSP produced samples");
    let peak = samples.iter().map(|&s| (s as i32).abs()).max().unwrap();
    assert!(peak > 0, "audio is audible (peak {peak})");
    // One DSP sample per 32 SPC700 cycles; 20 frames is ~60*17k/32 samples.
    assert!(samples.len() / 2 > 5_000, "sample rate is sane: {}", samples.len() / 2);
}
