//! Mid-scanline register effects: a register written while a visible line is
//! being drawn must apply from that pixel on, not to the whole line or the
//! next frame.

use ezsnes::cartridge::Cartridge;
use ezsnes::machine::Machine;

fn build_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    let mut code: Vec<u8> = Vec::new();
    let lda = |c: &mut Vec<u8>, v: u8| c.extend([0xA9, v]);
    let sta = |c: &mut Vec<u8>, a: u16| c.extend([0x8D, a as u8, (a >> 8) as u8]);

    // BG1 mode 0, map at 0x0000 (tile 0 everywhere), tile 0 at 0x1000 = red.
    lda(&mut code, 0x80); sta(&mut code, 0x2115);
    lda(&mut code, 0x00); sta(&mut code, 0x2116);
    lda(&mut code, 0x00); sta(&mut code, 0x2117);
    lda(&mut code, 0x00); sta(&mut code, 0x2118);
    lda(&mut code, 0x00); sta(&mut code, 0x2119);
    lda(&mut code, 0x00); sta(&mut code, 0x2116);
    lda(&mut code, 0x10); sta(&mut code, 0x2117);
    for _ in 0..8 {
        lda(&mut code, 0xFF); sta(&mut code, 0x2118);
        lda(&mut code, 0xFF); sta(&mut code, 0x2119);
    }
    lda(&mut code, 0x03); sta(&mut code, 0x2121);
    lda(&mut code, 0x1F); sta(&mut code, 0x2122);
    lda(&mut code, 0x00); sta(&mut code, 0x2122);
    lda(&mut code, 0x00); sta(&mut code, 0x2105);
    lda(&mut code, 0x00); sta(&mut code, 0x2107);
    lda(&mut code, 0x01); sta(&mut code, 0x210B);
    lda(&mut code, 0x0F); sta(&mut code, 0x2100);
    lda(&mut code, 0x01); sta(&mut code, 0x212C);

    // Every frame: wait for VBlank (bit 7 = 1), turn the screen on (TM=1),
    // wait for VBlank to end, then delay so that TM=0 lands mid-way through
    // the first visible line, and loop.
    let loop_start = code.len();
    code.extend([
        0xAD, 0x12, 0x42, // LDA $4212
        0x89, 0x80,       // BIT #$80
        0xF0, 0xF9,       // BEQ back  (wait until VBlank)
        0xA9, 0x01,       // LDA #$01
        0x8D, 0x2C, 0x21, // STA $212C  (TM=1: BG1 on)
        0xAD, 0x12, 0x42, // LDA $4212
        0x89, 0x80,       // BIT #$80
        0xD0, 0xF9,       // BNE back  (wait until VBlank ends)
    ]);
    // Delay ~340 cycles (~1.5 lines): 165 NOPs (330 cycles) + LDA/STA (6).
    code.extend(std::iter::repeat_n(0xEAu8, 165));
    code.extend([
        0xA9, 0x00,       // LDA #$00
        0x8D, 0x2C, 0x21, // STA $212C  (TM=0: black from here on)
    ]);
    // Jump back to the loop (JMP abs, 3 bytes; a BRA only reaches +-128).
    // The ROM is LoROM mapped at $8000, so the CPU address is $8000 + offset.
    let target = 0x8000 + loop_start;
    code.extend([0x4C, target as u8, (target >> 8) as u8]);

    rom[..code.len()].copy_from_slice(&code);
    rom[0x7FC0..0x7FC4].copy_from_slice(b"SNES");
    rom[0x7FD5] = 0x20;
    rom[0x7FD6] = 0x07;
    rom[0x7FD9] = 0x33;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn mid_scanline_register_write_splits_the_line() {
    let cart = Cartridge::from_image(&build_rom()).unwrap();
    let mut m = Machine::new(cart);
    m.reset();
    // First frame sets up the PPU; the split happens on the following frames.
    for _ in 0..8 {
        m.run_frame();
    }
    let frame = m.frame_packed();
    assert_eq!(m.frame_width(), 256);
    let mut split: Option<(usize, usize, usize)> = None;
    for y in 0..224 {
        let row = &frame[y * 256..(y + 1) * 256];
        let first_red = row.iter().position(|&p| p == 0x00FF0000);
        let last_red = row.iter().rposition(|&p| p == 0x00FF0000);
        if let (Some(a), Some(b)) = (first_red, last_red) {
            // A split line: red on the left, black from some column on.
            if a == 0 && b < 250 && row[b + 1] == 0 {
                split = Some((y, a, b));
                break;
            }
        }
    }
    assert!(
        split.is_some(),
        "expected at least one scanline with red then black (mid-line TM change)"
    );
    let (y, _, b) = split.unwrap();
    eprintln!("split on line {y}, red through column {b}");
}
