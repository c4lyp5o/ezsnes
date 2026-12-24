//! Save-state tests: the machine must round-trip through `save`/`load` and
//! then continue identically to a run that never loaded a state.

use ezsnes::cartridge::Cartridge;
use ezsnes::machine::Machine;

fn tiny_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    let mut code: Vec<u8> = Vec::new();
    let lda = |c: &mut Vec<u8>, v: u8| c.extend([0xA9, v]);
    let sta = |c: &mut Vec<u8>, a: u16| c.extend([0x8D, a as u8, (a >> 8) as u8]);
    // Write a value that counts up in WRAM each VBlank, and draw something.
    lda(&mut code, 0x80); sta(&mut code, 0x2115);
    lda(&mut code, 0x00); sta(&mut code, 0x2116);
    lda(&mut code, 0x00); sta(&mut code, 0x2117);
    lda(&mut code, 0x00); sta(&mut code, 0x2118);
    lda(&mut code, 0x00); sta(&mut code, 0x2119);
    lda(&mut code, 0x00); sta(&mut code, 0x2105);
    lda(&mut code, 0x00); sta(&mut code, 0x2107);
    lda(&mut code, 0x01); sta(&mut code, 0x210B);
    lda(&mut code, 0x0F); sta(&mut code, 0x2100);
    lda(&mut code, 0x01); sta(&mut code, 0x212C);
    // Counter loop: INC $0100
    code.extend([0xEE, 0x00, 0x01, 0x80, 0xFB]); // INC $0100 ; BRA back
    rom[..code.len()].copy_from_slice(&code);
    rom[0x7FC0..0x7FC4].copy_from_slice(b"SNES");
    rom[0x7FD5] = 0x20;
    rom[0x7FD6] = 0x07;
    rom[0x7FD9] = 0x33;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

fn machine() -> Machine {
    let cart = Cartridge::from_image(&tiny_rom()).unwrap();
    let mut m = Machine::new(cart);
    m.reset();
    m
}

#[test]
fn save_load_continues_identically() {
    let mut a = machine();
    for _ in 0..3 {
        a.run_frame();
    }
    let state = a.save();

    // Run A on for 5 more frames.
    for _ in 0..5 {
        a.run_frame();
    }

    // Load the state into a fresh machine (same ROM) and run the same 5.
    let mut b = machine();
    b.load(&state).expect("state loads");
    for _ in 0..5 {
        b.run_frame();
    }

    assert_eq!(a.frame(), b.frame(), "frames after load match the original run");
    assert_eq!(a.cpu.pc, b.cpu.pc);
    assert_eq!(a.wram, b.wram, "WRAM matches after the same number of frames");
    assert_eq!(a.apu.spc.pc, b.apu.spc.pc);
    assert_eq!(a.apu.spc.cycles, b.apu.spc.cycles);
    assert_eq!(a.frame_count, b.frame_count);
}

#[test]
fn load_rejects_wrong_magic_and_truncation() {
    let mut m = machine();
    m.run_frame();
    let state = m.save();

    let mut bad = state.clone();
    bad[0] ^= 0xFF;
    assert!(m.load(&bad).is_err(), "bad magic rejected");

    let truncated = &state[..state.len() / 2];
    assert!(m.load(truncated).is_err(), "truncated state rejected");

    let mut extra = state.clone();
    extra.push(0);
    assert!(m.load(&extra).is_err(), "trailing garbage rejected");
}

#[test]
fn load_rejects_a_different_rom() {
    let m = machine();
    let other = machine();
    let state = other.save();
    // Corrupt the ROM-id field (8 bytes right after the 9-byte magic).
    let mut s = state.clone();
    s[9] ^= 0x01;
    let mut target = m;
    assert!(target.load(&s).is_err(), "state from another ROM rejected");
}
