//! End-to-end machine test: a tiny LoROM program sets up BG1 with tile 0
//! filled with colour 3 (red) and the renderer must produce a red frame.

use ezsnes::cartridge::Cartridge;
use ezsnes::machine::Machine;

/// Assemble the same program as tools/mk_test_rom.py.
fn tiny_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    let mut code: Vec<u8> = Vec::new();
    let lda = |c: &mut Vec<u8>, v: u8| c.extend([0xA9, v]);
    let sta = |c: &mut Vec<u8>, a: u16| c.extend([0x8D, a as u8, (a >> 8) as u8]);

    // VRAM high-byte-first, word address 0: BG1 map entry 0 = tile 0.
    lda(&mut code, 0x80); sta(&mut code, 0x2115);
    lda(&mut code, 0x00); sta(&mut code, 0x2116);
    lda(&mut code, 0x00); sta(&mut code, 0x2117);
    lda(&mut code, 0x00); sta(&mut code, 0x2118);
    lda(&mut code, 0x00); sta(&mut code, 0x2119);

    // Tile 0 at word 0x1000: 8 rows of 0xFFFF -> colour 3 everywhere.
    lda(&mut code, 0x00); sta(&mut code, 0x2116);
    lda(&mut code, 0x10); sta(&mut code, 0x2117);
    for _ in 0..8 {
        lda(&mut code, 0xFF); sta(&mut code, 0x2118);
        lda(&mut code, 0xFF); sta(&mut code, 0x2119);
    }

    // CGRAM colour 3 = red (R=31).
    lda(&mut code, 0x03); sta(&mut code, 0x2121);
    lda(&mut code, 0x1F); sta(&mut code, 0x2122);
    lda(&mut code, 0x00); sta(&mut code, 0x2122);

    // BG1: mode 0, map base 0, tile base 0x1000, scroll 0.
    lda(&mut code, 0x00); sta(&mut code, 0x2105);
    lda(&mut code, 0x00); sta(&mut code, 0x2107);
    lda(&mut code, 0x01); sta(&mut code, 0x210B);
    for a in [0x210D, 0x210D, 0x210E, 0x210E] { lda(&mut code, 0x00); sta(&mut code, a); }

    // Display on: brightness 15, main screen BG1.
    lda(&mut code, 0x0F); sta(&mut code, 0x2100);
    lda(&mut code, 0x01); sta(&mut code, 0x212C);
    code.extend([0x80, 0xFE]); // BRA *

    rom[..code.len()].copy_from_slice(&code);
    rom[0x7FC0..0x7FC4].copy_from_slice(b"SNES");
    rom[0x7FD5] = 0x20;
    rom[0x7FD6] = 0x07;
    rom[0x7FD9] = 0x33;
    rom[0x7FFC..0x7FFE].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

#[test]
fn renders_a_red_frame() {
    let rom = tiny_rom();
    let cart = Cartridge::from_image(&rom).expect("LoROM header parses");
    let mut m = Machine::new(cart);
    m.reset();
    m.run_frame();
    m.run_frame();
    let frame = m.frame_packed();
    assert_eq!(m.frame_width(), 256);
    assert_eq!(frame.len(), 256 * 224);
    assert_eq!(frame[0], 0x00FF0000, "top-left pixel is red");
    assert_eq!(frame[128 + 112 * 256], 0x00FF0000, "centre pixel is red");
    assert!(frame.iter().all(|&p| p == 0x00FF0000));
}
