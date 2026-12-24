//! SNES cartridge images: header parsing, LoROM/HiROM/ExHiROM mapping, battery SRAM.
//!
//! Plain cartridges and those with an SA-1 (see [`crate::sa1`]), SuperFX (see
//! [`crate::superfx`]), CX4 (see [`crate::cx4`]), S-DD1 (see [`crate::sdd1`])
//! or DSP-1 chip (see [`crate::dsp1`]) are implemented. Games that need another
//! coprocessor chip (SPC7110, S-RTC, ...) are refused at load time with an
//! explicit message rather than silently running with the wrong banks.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapping {
    LoRom,
    HiRom,
    /// HiROM over 4 MiB: the first 4 MiB in $80-$FF, the rest in $00-$7D.
    ExHiRom,
    /// The S-DD1 chip maps the ROM: LoROM in the system banks, and blocks of
    /// 1 MiB in $C0-$FF.
    Sdd1,
    /// The SA-1 chip maps the ROM, in blocks of 1 MiB, and the save RAM.
    Sa1,
    /// SuperFX boards show the ROM both ways: like LoROM in the system banks,
    /// in whole banks in $40-$5F. Their RAM is the chip's work RAM.
    SuperFx,
}

#[derive(Clone, Debug)]
pub struct Cartridge {
    pub mapping: Mapping,
    pub rom: Vec<u8>,
    /// Battery-backed SRAM (usually 8 KiB, occasionally larger).
    pub sram: Vec<u8>,
    pub battery: bool,
    /// The cartridge has a DSP-1 chip.
    pub dsp1: bool,
    /// The cartridge has a CX4 chip.
    pub cx4: bool,
    /// FNV-1a of the ROM image, used to tie save states to a cartridge.
    pub rom_id: u64,
    /// ROM base (`base + off`) of each half bank (`bank << 1 | off >> 15`),
    /// or [`UNMAPPED`]. Built once at load so `read_rom` needs no range
    /// checks or modulo in the hot path.
    half_base: [i32; 512],
    /// The block registers of the SA-1 ($2220-$2223) or S-DD1 ($4804-$4807).
    blocks: [u8; 4],
    /// `rom.len()-1` when that is a power of two, so the wrap is a mask
    /// instead of a `%` in the fetch path.
    rom_mask: Option<u32>,
}

/// Marker for half a bank with no ROM behind it.
const UNMAPPED: i32 = i32::MIN;

/// The lookup table for [`Cartridge::rom_offset`]'s rules, for an image of
/// `len` bytes.
fn build_half_bases(mapping: Mapping, blocks: [u8; 4], len: usize) -> [i32; 512] {
    std::array::from_fn(|i| {
        let start = (i & 1) << 15;
        match unwrapped_offset(mapping, blocks, i >> 1, start) {
            Some(at) => mirror(at, len) as i32 - start as i32,
            None => UNMAPPED,
        }
    })
}

/// Where `at` is in an image of `len` bytes. Past its end a ROM repeats, and
/// one of an odd size is two chips, of which the smaller repeats in its own
/// half: 6 MiB are 4 and then 2 and 2 again.
fn mirror(mut at: usize, len: usize) -> usize {
    let (mut base, mut size) = (0, len);
    while at >= size && size > 0 {
        let chip = 1 << at.ilog2();
        at -= chip;
        if size > chip {
            size -= chip;
            base += chip;
        }
    }
    base + at
}

/// Where `bank:off` is in an endless ROM image.
///
/// LoROM puts 32 KiB in the upper half of each bank; banks $40-$7D and
/// $C0-$FF repeat it in the lower half (save RAM, where there is any, comes
/// first). HiROM puts 64 KiB in each bank; $00-$3F and $80-$BF show only the
/// upper half of it. $80-$FF repeat $00-$7F. The lower half of a system bank
/// is not cartridge ROM, and $7E/$7F are work RAM.
///
/// The SA-1 shows four blocks of 1 MiB: whole in $C0-$FF, 16 banks each, and
/// LoROM-style in $00-$1F, $20-$3F, $80-$9F and $A0-$BF. The latter are the
/// first four blocks unless bit 7 of the block's register is set.
///
/// The S-DD1 shows its four blocks in $C0-$FF too. Bit 7 of the second and the
/// fourth block's register makes $20-$3F and $A0-$BF repeat the 32 banks below.
fn unwrapped_offset(mapping: Mapping, blocks: [u8; 4], bank: usize, off: usize) -> Option<usize> {
    let system = bank & 0x40 == 0;
    if (system && off < 0x8000) || matches!(bank, 0x7E | 0x7F) {
        return None;
    }
    Some(match mapping {
        Mapping::LoRom => (bank & 0x7F) << 15 | (off & 0x7FFF),
        Mapping::HiRom => (bank & 0x3F) << 16 | off,
        Mapping::ExHiRom => (!bank & 0x80) << 15 | (bank & 0x3F) << 16 | off,
        Mapping::Sdd1 if system => {
            let repeat = blocks[if bank & 0x80 == 0 { 1 } else { 3 }] & 0x80 != 0;
            (bank & if repeat { 0x1F } else { 0x3F }) << 15 | (off & 0x7FFF)
        }
        Mapping::Sdd1 if bank < 0xC0 => return None,
        Mapping::Sdd1 => (blocks[bank >> 4 & 3] as usize & 15) << 20 | (bank & 0x0F) << 16 | off,
        Mapping::SuperFx if system => (bank & 0x3F) << 15 | (off & 0x7FFF),
        Mapping::SuperFx if bank & 0x7F >= 0x60 => return None,
        Mapping::SuperFx => (bank & 0x1F) << 16 | off,
        Mapping::Sa1 if system => {
            let i = (bank >> 6 & 2) | (bank >> 5 & 1);
            let block = if blocks[i] & 0x80 != 0 { blocks[i] as usize & 7 } else { i };
            block << 20 | (bank & 0x1F) << 15 | (off & 0x7FFF)
        }
        Mapping::Sa1 if bank < 0xC0 => return None,
        Mapping::Sa1 => (blocks[bank >> 4 & 3] as usize & 7) << 20 | (bank & 0x0F) << 16 | off,
    })
}

impl Cartridge {
    pub fn mapping_name(&self) -> &'static str {
        match self.mapping {
            Mapping::LoRom => "LoROM",
            Mapping::HiRom => "HiROM",
            Mapping::ExHiRom => "ExHiROM",
            Mapping::Sdd1 => "S-DD1",
            Mapping::Sa1 => "SA-1",
            Mapping::SuperFx => "SuperFX",
        }
    }

    /// Load from a .sfc/.smc file. A 512-byte copier header (common on old
    /// .smc dumps) is stripped when the internal header makes more sense
    /// without it; when that does not tell, the file size decides.
    pub fn from_sfc(bytes: &[u8]) -> Result<Self, String> {
        let score = |image: &[u8]| find_header(image).1;
        let skip = match bytes.get(512..) {
            Some(rest) if rest.len() >= 0x8000 => {
                let (with, without) = (score(bytes), score(rest));
                without > with || (without == with && bytes.len() % 1024 == 512)
            }
            _ => false,
        };
        let image = if skip { &bytes[512..] } else { bytes };
        // Any file can be picked or renamed. A cartridge has some of: a
        // checksum, a map mode, a title, a start address at sensible code.
        if image.len() >= 0x8000 && score(image) <= 0 {
            return Err("not a SNES ROM".into());
        }
        Self::from_image(image)
    }

    pub fn from_image(rom: &[u8]) -> Result<Self, String> {
        if rom.len() < 0x8000 {
            return Err("ROM image too small to hold the interrupt vectors".into());
        }
        let dsp = dsp_name(rom);
        let dsp1 = dsp == Some("DSP-1");
        if let Some(chip) = coprocessor_name(header_byte(rom, 0x16)).or(dsp.filter(|_| !dsp1)) {
            return Err(format!(
                "cartridge uses a {chip} coprocessor chip, which is not supported"
            ));
        }
        let mapping = match header_byte(rom, 0x16) {
            0x32 | 0x34 | 0x35 => Mapping::Sa1,
            0x13..=0x1A => Mapping::SuperFx,
            0x43 | 0x45 => Mapping::Sdd1,
            _ => detect_mapping(rom)?,
        };
        let blocks = [0, 1, 2, 3];
        let battery = matches!(header_byte(rom, 0x16) & 0x0f, 0x02 | 0x05 | 0x06 | 0x09 | 0x0a);
        let sram_size = match mapping {
            Mapping::SuperFx => superfx_ram_size(rom),
            _ => sram_size(rom),
        };
        let rom_id = fnv1a(rom);
        Ok(Self {
            mapping,
            rom: rom.to_vec(),
            sram: vec![0; sram_size],
            battery,
            dsp1,
            cx4: header_byte(rom, 0x16) == 0xF3,
            rom_id,
            half_base: build_half_bases(mapping, blocks, rom.len()),
            blocks,
            rom_mask: if rom.len().is_power_of_two() {
                Some((rom.len() - 1) as u32)
            } else {
                None
            },
        })
    }

    pub fn rom_blocks(&self) -> [u8; 4] {
        self.blocks
    }

    /// Show other 1 MiB blocks of the ROM: the SA-1's $2220-$2223 or the
    /// S-DD1's $4804-$4807.
    pub fn set_rom_blocks(&mut self, blocks: [u8; 4]) {
        if blocks != self.blocks {
            self.blocks = blocks;
            self.half_base = build_half_bases(self.mapping, blocks, self.rom.len());
        }
    }

    /// Hot-path ROM fetch: the same bytes as `rom_offset(addr)` +
    /// `rom[...]`, but via the per-bank table so there is no range check and
    /// (for power-of-two ROMs) no modulo.
    pub fn read_rom(&self, addr: u32) -> u8 {
        let off = (addr & 0xFFFF) as i32;
        let base = self.half_base[(addr >> 15 & 0x1FF) as usize];
        if base == UNMAPPED {
            return 0;
        }
        self.rom_byte((base + off) as u32)
    }

    /// The byte at `index` in the image, which repeats past its end.
    pub fn rom_byte(&self, index: u32) -> u8 {
        let i = match self.rom_mask {
            Some(m) => (index & m) as usize,
            None => (index as usize) % self.rom.len().max(1),
        };
        self.rom[i]
    }

    /// Where the 8 KiB page at `addr` starts in `rom`, when `read_rom` would
    /// read the whole page from there in one piece.
    pub fn rom_page(&self, addr: u32) -> Option<usize> {
        let off = (addr & 0xE000) as i32;
        let base = self.half_base[(addr >> 15 & 0x1FF) as usize];
        if base == UNMAPPED {
            return None;
        }
        let at = (base + off) as usize % self.rom.len().max(1);
        (at + 0x2000 <= self.rom.len()).then_some(at)
    }

    /// The offset in `rom` behind `addr`; the image repeats past its end.
    pub fn rom_offset(&self, addr: u32) -> Option<usize> {
        let (bank, off) = ((addr >> 16 & 0xFF) as usize, (addr & 0xFFFF) as usize);
        unwrapped_offset(self.mapping, self.blocks, bank, off).map(|i| mirror(i, self.rom.len()))
    }

    /// Whether `addr` is a register or RAM of the SuperFX.
    pub fn superfx_sees(&self, addr: u32) -> bool {
        (addr & 0x40_0000 == 0 && matches!(addr & 0xFFFF, 0x3000..=0x34FF)) || self.sram_offset(addr).is_some()
    }

    /// The DSP-1 register behind `addr`: its data (false) or status (true).
    /// HiROM boards have it below the ROM, LoROM boards in place of the
    /// second megabyte, or of nothing at all in bigger games.
    pub fn dsp1_status(&self, addr: u32) -> Option<bool> {
        if !self.dsp1 {
            return None;
        }
        let (bank, off) = (addr >> 16 & 0x7F, addr & 0xFFFF);
        match self.mapping {
            Mapping::HiRom => (bank < 0x20 && (0x6000..0x8000).contains(&off)).then_some(off >= 0x7000),
            _ if self.rom.len() <= 0x10_0000 => {
                ((0x20..0x40).contains(&bank) && off >= 0x8000).then_some(off >= 0xC000)
            }
            _ => ((0x60..0x70).contains(&bank) && off < 0x8000).then_some(off >= 0x4000),
        }
    }

    /// SRAM mapping (battery-backed save RAM).
    pub fn sram_offset(&self, addr: u32) -> Option<usize> {
        if self.sram.is_empty() {
            return None;
        }
        let bank = ((addr >> 16) & 0xFF) as usize;
        let off = (addr & 0xFFFF) as usize;
        let index = match self.mapping {
            // The chip decides; see `Sa1::snes_read`.
            Mapping::Sa1 => None,
            // All of it in $70-$71 and wherever else no ROM is, its first
            // 8 KiB in every system bank.
            Mapping::SuperFx => match bank & 0x7F {
                0x00..=0x3F => (0x6000..0x8000).contains(&off).then(|| off - 0x6000),
                0x60..=0x7D => Some((bank & 1) << 16 | off),
                _ if bank >= 0xFE => Some((bank & 1) << 16 | off),
                _ => None,
            },
            // SHVC-LJ3M-01, the only board of this kind.
            Mapping::ExHiRom => ((0x80..0xC0).contains(&bank) && (0x6000..0x8000).contains(&off))
                .then(|| (bank & 0x3F) * 0x2000 + (off - 0x6000)),
            Mapping::Sdd1 => match bank {
                0x70..=0x73 => Some((bank & 3) * 0x8000 + (off & 0x7FFF)),
                _ => (bank & 0x40 == 0 && (0x6000..0x8000).contains(&off))
                    .then(|| (bank & 0x3F) * 0x2000 + (off - 0x6000)),
            },
            Mapping::HiRom => {
                if (0x20..=0x3F).contains(&bank) || (0xA0..=0xBF).contains(&bank) {
                    if (0x6000..=0x7FFF).contains(&off) {
                        let b = bank & 0x1F;
                        Some(b * 0x2000 + (off - 0x6000))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Mapping::LoRom => {
                if (0x70..=0x7D).contains(&bank) || (0xF0..=0xFF).contains(&bank) {
                    if off & 0x8000 == 0 {
                        let b = bank & 0x0F;
                        Some(b * 0x8000 + off)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        }?;
        // A chip smaller than its window repeats.
        Some(index % self.sram.len())
    }

    /// Read the cartridge: save RAM where it is mapped, ROM elsewhere.
    pub fn read(&self, addr: u32) -> u8 {
        match self.sram_offset(addr) {
            Some(i) => self.sram[i],
            None => self.read_rom(addr),
        }
    }

    pub fn read_sram(&self, addr: u32) -> u8 {
        match self.sram_offset(addr) {
            Some(i) => self.sram[i],
            None => 0,
        }
    }

    pub fn write_sram(&mut self, addr: u32, value: u8) {
        if let Some(i) = self.sram_offset(addr) {
            self.sram[i] = value;
        }
    }

    pub fn load_battery(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        self.set_battery(&data)
    }

    /// Fill save RAM from the contents of a battery file.
    pub fn set_battery(&mut self, data: &[u8]) -> Result<(), String> {
        // A file from 0.1.0 can have another size; what fits is the same.
        if data.len() == old_sram_size(&self.rom) {
            let n = data.len().min(self.sram.len());
            self.sram[..n].copy_from_slice(&data[..n]);
            return Ok(());
        }
        if data.len() != self.sram.len() {
            return Err(format!(
                "save RAM size mismatch: file has {}, cartridge has {}",
                data.len(),
                self.sram.len()
            ));
        }
        self.sram.copy_from_slice(data);
        Ok(())
    }

    pub fn save_battery(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        std::fs::write(path, &self.sram)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// Where the internal header is (LoROM $7FC0, HiROM $FFC0, ExHiROM $40FFC0)
/// and how sure that is. Nothing in the file says which it is, so each place
/// is scored on what it holds; LoROM wins a tie.
fn find_header(rom: &[u8]) -> (usize, i32) {
    let mut best = (0x7FC0, i32::MIN);
    for at in [0x7FC0, 0xFFC0, 0x40_FFC0] {
        let score = header_score(rom, at);
        if score > best.1 {
            best = (at, score);
        }
    }
    best
}

/// How much the 64 bytes at `at` look like the header of a cartridge that
/// keeps it there.
fn header_score(rom: &[u8], at: usize) -> i32 {
    let Some(h) = rom.get(at..at + 0x40) else { return i32::MIN };
    let word = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let mut score = 0;
    // The checksum and its complement.
    if word(0x1C) ^ word(0x1E) == 0xFFFF {
        score += 4;
    }
    // Map mode: 001smmmm, s = fast ROM, mmmm odd for the HiROM family. $23,
    // the SA-1, keeps its header where LoROM does.
    let hirom = at != 0x7FC0;
    if h[0x15] & 0xE0 == 0x20 && (h[0x15] & 1 != 0 && h[0x15] != 0x23) == hirom {
        score += 2;
    }
    if h[..0x15].iter().all(|c| matches!(c, 0x20..=0x7E | 0xA0..=0xDF)) {
        score += 1; // a title in ASCII or half-width kana
    }
    // The reset vector must point into ROM, at a plausible first instruction.
    let reset = word(0x3C) as usize;
    if reset < 0x8000 {
        return score - 8;
    }
    let start = if hirom { (at & !0xFFFF) + reset } else { reset - 0x8000 };
    score
        + match rom[start] {
            // SEI, CLC, SEC, STZ, JMP, JML
            0x78 | 0x18 | 0x38 | 0x9C | 0x4C | 0x5C => 4,
            // REP, SEP, LDA/LDX/LDY, JSR, JSL
            0xC2 | 0xE2 | 0xA9 | 0xA2 | 0xA0 | 0xAD | 0xAE | 0xAC | 0xAF | 0x20 | 0x22 => 2,
            // BRK, COP, STP, WDM, SBC long,X (erased ROM)
            0x00 | 0x02 | 0xDB | 0x42 | 0xFF => -4,
            _ => 0,
        }
}

fn header_byte(rom: &[u8], field: usize) -> u8 {
    let i = find_header(rom).0 + field;
    if i < rom.len() { rom[i] } else { 0 }
}

/// The mapping is the one the header's place implies. The map-mode byte
/// ($FFD5) only tells the variants ezsnes cannot run apart.
fn detect_mapping(rom: &[u8]) -> Result<Mapping, String> {
    let at = find_header(rom).0;
    let mode = header_byte(rom, 0x15);
    match at {
        0x7FC0 => Ok(Mapping::LoRom),
        _ if matches!(mode, 0x2A | 0x3A) => Err("this cartridge's memory layout is not supported".into()),
        // The first 4 MiB of an ExHiROM image can hold a copy of the header.
        0xFFC0 if !matches!(mode, 0x25 | 0x35) => Ok(Mapping::HiRom),
        _ if rom.len() > 0x40_0000 => Ok(Mapping::ExHiRom),
        _ => Err("ExHiROM image is cut short: it must be over 4 MiB".into()),
    }
}

/// Which of the four DSP chips the cartridge has. The header does not tell
/// them apart, but three of them are in one game each.
fn dsp_name(rom: &[u8]) -> Option<&'static str> {
    if !matches!(header_byte(rom, 0x16), 0x03..=0x05) {
        return None;
    }
    let at = find_header(rom).0;
    let title = rom.get(at..at + 21).unwrap_or(&[]).to_ascii_uppercase();
    Some(match () {
        _ if title.starts_with(b"DUNGEON MASTER") => "DSP-2",
        _ if title.starts_with(b"SD\xB6\xDE\xDD\xC0\xDE\xD1GX") || title.starts_with(b"SD GUNDAM GX") => "DSP-3",
        _ if title.starts_with(b"TOP GEAR 3000") || title.starts_with(b"PLANETS CHAMP") => "DSP-4",
        _ => "DSP-1",
    })
}

/// Name of a coprocessor ezsnes cannot run, from the chipset byte (FFD6h).
/// Returns None for a plain ROM (with or without RAM/battery) and for values
/// that match no known chip, so a junk header byte does not stop a plain cart.
fn coprocessor_name(chipset: u8) -> Option<&'static str> {
    match chipset {
        0x25 => Some("OBC1"),
        0x55 => Some("S-RTC"),
        0xE3 => Some("Super Game Boy"),
        0xE5 => Some("Satellaview"),
        0xF5 | 0xF9 => Some("SPC7110"),
        0xF6 => Some("ST010/ST011"),
        0xF0..=0xF2 | 0xF4..=0xFF => Some("custom"),
        _ => None,
    }
}

/// Save RAM size from the header ($FFD8): 1 KiB << n, 0 for none. A junk
/// byte gets the common 8 KiB.
fn sram_size(rom: &[u8]) -> usize {
    match header_byte(rom, 0x18) {
        0 => 0,
        n @ 1..=8 => 0x400 << n,
        _ => 0x2000,
    }
}

/// The SuperFX's RAM size: 1 KiB << n in the extended header ($FFBD), which
/// is there when the maker's code is $33. The first games have 32 KiB.
fn superfx_ram_size(rom: &[u8]) -> usize {
    let at = find_header(rom).0;
    match (header_byte(rom, 0x1A), rom[at - 3]) {
        (0x33, n @ 1..=7) => 0x400 << n,
        _ => 0x8000,
    }
}

/// The size version 0.1.0 gave save RAM. It read the ROM size byte ($FFD7)
/// by mistake; `load_battery` still takes files of that size.
fn old_sram_size(rom: &[u8]) -> usize {
    match header_byte(rom, 0x17) & 7 {
        2 => 0x8000,
        4 => 0x20000,
        5 => 0x10000,
        _ => 0x2000,
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01B3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(size: usize, map_mode: u8) -> Vec<u8> {
        let mut r: Vec<u8> = (0..size).map(|i| (i & 0xFF) as u8).collect();
        let h = if map_mode & 1 != 0 { 0xFFC0 } else { 0x7FC0 };
        r[h..h + 4].copy_from_slice(b"SNES");
        r[h + 0x15] = map_mode;
        r[h + 0x16] = 0; // chipset: plain ROM
        r[h + 0x17] = 1;
        r
    }

    #[test]
    fn files_that_are_not_roms_are_refused() {
        // Noise, as in a picture or an archive, with a start address in ROM.
        let mut x = 1u32;
        let mut noise: Vec<u8> = (0..0x10000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        for at in [0x7FFC, 0xFFFC] {
            noise[at..at + 2].copy_from_slice(&0x9000u16.to_le_bytes());
        }
        (noise[0x1000], noise[0x9000]) = (0x64, 0x64);
        assert!(Cartridge::from_sfc(&noise).unwrap_err().contains("not a SNES ROM"));
        assert!(Cartridge::from_sfc(&vec![0; 0x8000]).is_err(), "blank");
        // A headerless home-made program still runs: it starts with SEI.
        noise[0x1000] = 0x78;
        assert!(Cartridge::from_sfc(&noise).is_ok());
    }

    #[test]
    fn lorom_reads_high_half_of_each_32k_bank() {
        let cart = Cartridge::from_image(&rom(0x20000, 0x20)).unwrap();
        assert_eq!(cart.mapping, Mapping::LoRom);
        assert_eq!(cart.read_rom(0x008000), cart.rom[0]);
        assert_eq!(cart.read_rom(0x00FFFF), cart.rom[0x7FFF]);
        assert_eq!(cart.read_rom(0x018000), cart.rom[0x8000]);
    }

    #[test]
    fn lorom_system_area_is_not_rom() {
        let cart = Cartridge::from_image(&rom(0x20000, 0x20)).unwrap();
        assert_eq!(cart.read_rom(0x000000), 0); // not cartridge ROM
    }

    #[test]
    fn hirom_reads_whole_banks() {
        let cart = Cartridge::from_image(&rom(0x10000, 0x31)).unwrap();
        assert_eq!(cart.mapping, Mapping::HiRom);
        assert_eq!(cart.read_rom(0x400000), cart.rom[0]);
        assert_eq!(cart.read_rom(0x40FFFF), cart.rom[0xFFFF]);
        assert_eq!(cart.read_rom(0x410000), cart.rom[0]); // bank 1 wraps to bank 0 in a 64 KiB image
    }

    #[test]
    fn lorom_sram_at_70_bank() {
        let mut cart = Cartridge::from_image(&rom(0x20000, 0x20)).unwrap();
        cart.write_sram(0x700000, 0xAB);
        assert_eq!(cart.read_sram(0x700000), 0xAB);
    }

    #[test]
    fn sram_size_comes_from_its_own_header_byte() {
        for (byte, size) in [(0, 0), (1, 0x800), (3, 0x2000), (5, 0x8000), (7, 0x20000), (0xFF, 0x2000)] {
            let mut image = rom(0x20000, 0x20);
            image[0x7FD8] = byte;
            assert_eq!(Cartridge::from_image(&image).unwrap().sram.len(), size, "byte {byte}");
        }
        // 2 KiB repeats through the whole window.
        let mut image = rom(0x20000, 0x20);
        image[0x7FD8] = 1;
        let mut cart = Cartridge::from_image(&image).unwrap();
        cart.write_sram(0x700010, 0x77);
        assert_eq!(cart.read_sram(0x700810), 0x77);
    }

    /// Version 0.1.0 sized the file by the ROM size byte.
    #[test]
    fn an_old_battery_file_of_the_wrong_size_still_loads() {
        let mut image = rom(0x20000, 0x20);
        image[0x7FD7] = 5; // 64 KiB in 0.1.0
        image[0x7FD8] = 3; // really 8 KiB
        let mut cart = Cartridge::from_image(&image).unwrap();
        let path = std::env::temp_dir().join(format!("ezsnes-old-{}.sav", std::process::id()));
        std::fs::write(&path, vec![0x5A; 0x10000]).unwrap();
        cart.load_battery(&path).unwrap();
        assert_eq!(cart.sram, vec![0x5A; 0x2000]);
        std::fs::write(&path, vec![0; 0x123]).unwrap();
        assert!(cart.load_battery(&path).is_err(), "any other size is refused");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn battery_round_trip() {
        let image = rom(0x20000, 0x20);
        let mut cart = Cartridge::from_image(&image).unwrap();
        cart.battery = true;
        cart.write_sram(0x700000, 0x42);
        let path = std::env::temp_dir().join(format!("ezsnes-battery-{}.sav", std::process::id()));
        cart.save_battery(&path).unwrap();
        let mut cart2 = Cartridge::from_image(&image).unwrap();
        cart2.load_battery(&path).unwrap();
        assert_eq!(cart2.read_sram(0x700000), 0x42);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn coprocessor_cart_is_refused() {
        let mut image = rom(0x20000, 0x20);
        let h = 0x7FC0;
        image[h + 0x16] = 0x55; // S-RTC + RAM + battery
        let err = Cartridge::from_image(&image).unwrap_err();
        assert!(err.contains("S-RTC"), "message names the chip: {err}");
        image[h + 0x16] = 0xF5; // SPC7110
        let err = Cartridge::from_image(&image).unwrap_err();
        assert!(err.contains("SPC7110"), "message names the chip: {err}");
    }

    /// SuperFX boards show the ROM in halves and in whole banks, and the RAM
    /// in its own banks and below the ROM.
    #[test]
    fn superfx_boards() {
        let mut image = rom(0x10_0000, 0x20);
        image[0x7FC0 + 0x16] = 0x13;
        image[0x5_4321] = 0xA5;
        let cart = Cartridge::from_image(&image).unwrap();
        assert_eq!((cart.sram.len(), cart.battery), (0x8000, false));
        for addr in [0x0A_C321, 0x8A_C321, 0x45_4321, 0xC5_4321, 0x55_4321] {
            assert_eq!(cart.rom_offset(addr).map(|i| image[i]), Some(0xA5), "{addr:06X}");
            assert_eq!(cart.read_rom(addr), 0xA5, "{addr:06X}");
        }
        assert_eq!([0x70_1234, 0x71_9234, 0x3F_7234, 0xF0_1234].map(|a| cart.sram_offset(a)), [Some(0x1234); 4]);
        assert_eq!([0x45_4321, 0x00_5FFF, 0x0A_C321].map(|a| cart.sram_offset(a)), [None; 3]);
        // Later games give the size, and keep it with a battery.
        image[0x7FC0 + 0x16] = 0x15;
        image[0x7FC0 + 0x1A] = 0x33;
        image[0x7FBD] = 5;
        let cart = Cartridge::from_image(&image).unwrap();
        assert_eq!((cart.sram.len(), cart.battery), (0x8000, true));
        image[0x7FBD] = 7;
        assert_eq!(Cartridge::from_image(&image).unwrap().sram.len(), 0x2_0000);
    }

    #[test]
    fn the_dsp1_is_told_from_its_relatives() {
        for (title, chip) in [(&b"SUPER MARIO KART"[..], None), (b"Dungeon Master", Some("DSP-2")), (b"TOP GEAR 3000", Some("DSP-4"))] {
            let mut image = rom(0x20000, 0x20);
            image[0x7FC0..0x7FC0 + title.len()].copy_from_slice(title);
            image[0x7FC0 + 0x16] = 0x05;
            match (Cartridge::from_image(&image), chip) {
                (Ok(cart), None) => assert!(cart.dsp1 && cart.battery),
                (Err(e), Some(chip)) => assert!(e.contains(chip), "{e}"),
                (r, _) => panic!("{chip:?}: {:?}", r.map(|c| c.dsp1)),
            }
        }
    }

    #[test]
    fn junk_chipset_byte_does_not_refuse_a_plain_rom() {
        let mut image = rom(0x20000, 0x20);
        image[0x7FC0 + 0x16] = 0xD6; // not a known chip code
        assert!(Cartridge::from_image(&image).is_ok());
    }

    #[test]
    fn copier_header_is_stripped() {
        let plain = rom(0x20000, 0x20);
        let mut headered = vec![0u8; 512];
        headered.extend_from_slice(&plain);
        let a = Cartridge::from_sfc(&plain).unwrap();
        let b = Cartridge::from_sfc(&headered).unwrap();
        assert_eq!(a.rom_id, b.rom_id);
        assert_eq!(a.mapping, b.mapping);
    }

    #[test]
    fn fast_read_rom_matches_reference_for_both_mappings() {
        // Non-power-of-two (0x18000) and power-of-two (0x20000) images, each
        // with a LoROM and a HiROM header.
        for &size in &[0x18000usize, 0x20000] {
            for &(mapping, hdr) in &[(Mapping::LoRom, 0x7FC0usize), (Mapping::HiRom, 0xFFC0)] {
                let mut rom: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
                rom[hdr..hdr + 4].copy_from_slice(b"SNES");
                rom[hdr + 0x15] = if mapping == Mapping::LoRom { 0x20 } else { 0x31 };
                rom[hdr + 0x1C..hdr + 0x20].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
                rom[hdr + 0x3C..hdr + 0x3E].copy_from_slice(&0x8000u16.to_le_bytes());
                let cart = Cartridge::from_image(&rom).expect("test image loads");
                assert_eq!(cart.mapping, mapping);
                for bank in 0..256u32 {
                    for off in [0x0000u32, 0x1234, 0x6000, 0x7FFF, 0x8000, 0xBEEF, 0xFFFF] {
                        let addr = (bank << 16) | off;
                        let want = match cart.rom_offset(addr) {
                            Some(i) if i < cart.rom.len() => cart.rom[i],
                            _ => 0,
                        };
                        assert_eq!(
                            cart.read_rom(addr),
                            want,
                            "size {size:#x} {mapping:?} bank {bank:#04x} off {off:#06x}"
                        );
                    }
                }
            }
        }
    }

    /// An image laid out like a real cartridge: a game title, checksum and
    /// complement, and a reset vector to SEI. Each 32 KiB block starts with
    /// its own number.
    fn retail(size: usize, header: usize, map_mode: u8) -> Vec<u8> {
        let mut r = vec![0xFFu8; size];
        for (i, block) in r.chunks_mut(0x8000).enumerate() {
            block[0] = i as u8;
        }
        r[header..header + 0x15].copy_from_slice(b"A GAME WITH A TITLE  ");
        r[header + 0x15..header + 0x20]
            .copy_from_slice(&[map_mode, 0x02, 0x0A, 3, 1, 0x33, 0, 0xCB, 0xED, 0x34, 0x12]);
        r[header + 0x3C..header + 0x3E].copy_from_slice(&0x9000u16.to_le_bytes());
        r[if header == 0x7FC0 { 0x1000 } else { (header & !0xFFFF) + 0x9000 }] = 0x78;
        r
    }

    #[test]
    fn real_headers_are_detected() {
        let (lo, hi) = (Mapping::LoRom, Mapping::HiRom);
        // Slow and fast ROM; the last two have the wrong map mode.
        let cases = [
            (0x7FC0, 0x20, lo), (0x7FC0, 0x30, lo), (0xFFC0, 0x21, hi), (0xFFC0, 0x31, hi),
            (0x7FC0, 0x21, lo), (0xFFC0, 0x20, hi),
        ];
        for (header, mode, want) in cases {
            let image = retail(0x100000, header, mode);
            let cart = Cartridge::from_sfc(&image).unwrap();
            assert_eq!(cart.mapping, want, "header {header:#x}, mode {mode:#x}");
            assert_eq!(cart.read_rom(0x00FFFD), 0x90, "reset vector");
            assert_eq!(cart.read_rom(0x009000), 0x78, "first instruction");
            assert_eq!(cart.sram.len(), 0x2000);
            assert!(cart.battery);
            // The same with a copier header.
            let copied = Cartridge::from_sfc(&[vec![0; 512], image].concat()).unwrap();
            assert_eq!((copied.mapping, copied.rom_id), (want, cart.rom_id));
        }
    }

    /// 6 MiB: the first 4 in $80-$FF, the last 2 in $00-$7D, twice over.
    #[test]
    fn exhirom_boards() {
        let mut image = retail(0x60_0000, 0x40_FFC0, 0x35);
        for copy in [false, true] {
            if copy {
                // Tales of Phantasia has its header in the first half too.
                image.copy_within(0x40_FFC0..0x41_0000, 0xFFC0);
                image[0x9000] = 0x78;
            }
            let mut cart = Cartridge::from_sfc(&image).unwrap();
            assert_eq!((cart.mapping, cart.mapping_name()), (Mapping::ExHiRom, "ExHiROM"));
            let cases = [
                (0x00_8000, 0x81), (0x1F_8000, 0xBF), (0x20_8000, 0x81), (0x40_0000, 0x80), (0x5F_8000, 0xBF),
                (0x61_0000, 0x82), (0x80_8000, 0x01), (0xBF_8000, 0x7F), (0xC0_0000, 0x00), (0xFF_0000, 0x7E),
            ];
            for (addr, block) in cases {
                assert_eq!(cart.read_rom(addr), block, "{addr:06X}");
                assert_eq!(cart.rom_offset(addr).map(|i| cart.rom[i]), Some(block), "{addr:06X}");
            }
            cart.write_sram(0x80_6123, 0x5A);
            assert_eq!([0x80_6123, 0xBF_6123, 0x00_6123].map(|a| cart.read_sram(a)), [0x5A, 0x5A, 0]);
        }
        let err = Cartridge::from_sfc(&retail(0x10_0000, 0xFFC0, 0x35)).unwrap_err();
        assert!(err.contains("ExHiROM"), "{err}");
        assert!(Cartridge::from_sfc(&retail(0x60_0000, 0x40_FFC0, 0x3A)).is_err(), "the SPC7110's layout");
    }

    /// An odd size is two chips, and the smaller repeats in its own half.
    #[test]
    fn roms_of_odd_sizes_repeat_like_two_chips() {
        let at = |mib: usize| mirror(mib << 20, 3 << 20) >> 20;
        assert_eq!([0, 2, 3, 4, 6, 7].map(at), [0, 2, 2, 0, 2, 2]);
        assert_eq!([5, 6, 7, 8, 13].map(|mib| mirror(mib << 20, 5 << 20) >> 20), [4, 4, 4, 0, 4]);
        let cart = Cartridge::from_image(&retail(0x18_0000, 0x7FC0, 0x20)).unwrap();
        assert_eq!([0x2F_8000, 0x30_8000, 0x40_8000].map(|a| cart.read_rom(a)), [0x2F, 0x20, 0]);
    }

    /// The S-DD1's blocks, its two repeat bits and its save RAM.
    #[test]
    fn sdd1_boards() {
        let mut image = retail(0x60_0000, 0x7FC0, 0x32);
        image[0x7FC0 + 0x16] = 0x45;
        let mut cart = Cartridge::from_sfc(&image).unwrap();
        assert_eq!((cart.mapping, cart.battery), (Mapping::Sdd1, true));
        let read = |cart: &Cartridge, at: &[u32]| at.iter().map(|&a| cart.read_rom(a)).collect::<Vec<_>>();
        let at = [0x00_8000, 0x21_8000, 0x81_8000, 0xA1_8000, 0xC0_0000, 0xD0_8000, 0xE1_0000, 0xF0_0000];
        assert_eq!(read(&cart, &at), [0, 0x21, 1, 0x21, 0, 0x21, 0x42, 0x60]);
        cart.set_rom_blocks([5, 0x81, 4, 0x80]);
        assert_eq!(read(&cart, &at), [0, 1, 1, 1, 0xA0, 0x21, 0x82, 0]);
        assert_eq!(cart.read_rom(0x40_8000), 0);
        cart.write_sram(0x70_0123, 0x5A);
        assert_eq!([0x70_8123, 0x73_0123, 0x00_6123, 0xBF_6123].map(|a| cart.read_sram(a)), [0x5A; 4]);
    }

    /// Every bank of a 4 MiB LoROM and HiROM cartridge, by 32 KiB block.
    #[test]
    fn large_roms_reach_every_bank() {
        let cart = Cartridge::from_image(&retail(0x400000, 0x7FC0, 0x30)).unwrap();
        for bank in (0..0x7Eu32).chain(0x80..0x100) {
            assert_eq!(cart.read_rom(bank << 16 | 0x8000), bank as u8 & 0x7F, "LoROM {bank:02x}");
        }
        assert_eq!(cart.read_rom(0x400000), 0x40, "lower half repeats the upper");
        let cart = Cartridge::from_image(&retail(0x400000, 0xFFC0, 0x31)).unwrap();
        for bank in (0..0x7Eu32).chain(0x80..0x100) {
            let block = (bank as u8 & 0x3F) * 2;
            assert_eq!(cart.read_rom(bank << 16 | 0x8000), block + 1, "HiROM {bank:02x}");
            let lower = if bank & 0x40 != 0 { block } else { 0 };
            assert_eq!(cart.read_rom(bank << 16), lower, "HiROM {bank:02x}, lower half");
        }
    }

    #[test]
    fn hirom_save_ram_is_in_banks_20_to_3f() {
        let mut cart = Cartridge::from_image(&retail(0x100000, 0xFFC0, 0x31)).unwrap();
        for bank in [0x20, 0x30, 0x3F, 0xA0, 0xB0] {
            cart.write_sram(bank << 16 | 0x6123, bank as u8);
            assert_eq!(cart.read_sram(bank << 16 | 0x6123), bank as u8, "bank {bank:02x}");
        }
    }
}
