//! Reading a ROM file: a plain image, or the ROM inside a zip.
//!
//! The zip reader takes stored and deflated entries (what ROM archives use),
//! checks their CRC-32, and needs no crate: [`inflate`] is a small DEFLATE
//! (RFC 1951) decoder. Same reader as eznes, with the SNES extensions.

use std::path::Path;

/// A SNES image tops out at 16 MiB; anything bigger is refused before it is
/// inflated.
const MAX_ROM: usize = 16 * 1024 * 1024;

/// The ROM image at `path`, unzipped if it is a zip.
pub fn read(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.starts_with(b"PK\x03\x04") {
        unzip_rom(&bytes).map_err(|e| format!("{}: {e}", path.display()))
    } else {
        Ok(bytes)
    }
}

fn u16_at(b: &[u8], at: usize) -> Result<usize, String> {
    let s = b.get(at..at + 2).ok_or("zip: truncated")?;
    Ok(u16::from_le_bytes([s[0], s[1]]) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Result<usize, String> {
    let s = b.get(at..at + 4).ok_or("zip: truncated")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

/// The first `.sfc`/`.smc` file in a zip archive.
pub fn unzip_rom(zip: &[u8]) -> Result<Vec<u8>, String> {
    // The end-of-central-directory record is in the last 64 KiB + 22 bytes
    // (it may be followed by a comment).
    let low = zip.len().saturating_sub(0xffff + 22);
    let eocd = (low..=zip.len().saturating_sub(22))
        .rev()
        .find(|&i| zip[i..].starts_with(b"PK\x05\x06"))
        .ok_or("zip: no central directory")?;
    let entries = u16_at(zip, eocd + 10)?;
    let mut at = u32_at(zip, eocd + 16)?;
    for _ in 0..entries {
        if zip.get(at..at + 4) != Some(b"PK\x01\x02") {
            return Err("zip: bad central directory".into());
        }
        let method = u16_at(zip, at + 10)?;
        let crc = u32_at(zip, at + 16)? as u32;
        let packed = u32_at(zip, at + 20)?;
        let size = u32_at(zip, at + 24)?;
        let name_len = u16_at(zip, at + 28)?;
        let extra_len = u16_at(zip, at + 30)?;
        let comment_len = u16_at(zip, at + 32)?;
        let local = u32_at(zip, at + 42)?;
        let name = zip.get(at + 46..at + 46 + name_len).ok_or("zip: truncated")?;
        at += 46 + name_len + extra_len + comment_len;
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(b".sfc") || lower.ends_with(b".smc")) {
            continue;
        }
        if size > MAX_ROM {
            return Err("zip: the ROM inside is too large".into());
        }
        if zip.get(local..local + 4) != Some(b"PK\x03\x04") {
            return Err("zip: bad local header".into());
        }
        let start = local + 30 + u16_at(zip, local + 26)? + u16_at(zip, local + 28)?;
        let data = zip.get(start..start + packed).ok_or("zip: truncated")?;
        let out = match method {
            0 => data.to_vec(),
            8 => inflate(data, size)?,
            m => return Err(format!("zip: compression method {m} is not supported")),
        };
        if out.len() != size || crc32(&out) != crc {
            return Err("zip: the ROM inside is damaged (CRC mismatch)".into());
        }
        return Ok(out);
    }
    Err("zip: no .sfc or .smc file inside".into())
}

/// CRC-32 (IEEE), as zip uses.
pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    !data.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8))
}

/// Least-significant-bit-first reader over the compressed stream.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    count: u32,
}

impl Bits<'_> {
    fn take(&mut self, n: u32) -> Result<u32, String> {
        while self.count < n {
            let byte = *self.data.get(self.pos).ok_or("deflate: truncated")?;
            self.pos += 1;
            self.buf |= (byte as u32) << self.count;
            self.count += 8;
        }
        let v = self.buf & ((1u32 << n) - 1);
        self.buf >>= n;
        self.count -= n;
        Ok(v)
    }
}

/// A canonical Huffman code: how many codes of each length, and the
/// symbols in code order.
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, String> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut left = 1i32;
        for &c in &count[1..] {
            left = (left << 1) - c as i32;
            if left < 0 {
                return Err("deflate: bad code lengths".into());
            }
        }
        let mut offset = [0u16; 16];
        for len in 1..15 {
            offset[len + 1] = offset[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offset[l as usize] as usize] = s as u16;
                offset[l as usize] += 1;
            }
        }
        count[0] = 0;
        Ok(Self { count, symbol })
    }

    fn decode(&self, bits: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for &count in &self.count[1..] {
            code |= bits.take(1)? as i32;
            let count = count as i32;
            if code - first < count {
                return Ok(self.symbol[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("deflate: bad code".into())
    }
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Decompress a raw DEFLATE stream that should give `size` bytes.
pub fn inflate(data: &[u8], size: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(size.min(MAX_ROM));
    let mut bits = Bits { data, pos: 0, buf: 0, count: 0 };
    loop {
        let last = bits.take(1)? == 1;
        match bits.take(2)? {
            0 => {
                // Stored: from the next byte boundary, LEN and its complement.
                bits.buf = 0;
                bits.count = 0;
                let len = u16_at(data, bits.pos).map_err(|_| "deflate: truncated")?;
                let nlen = u16_at(data, bits.pos + 2).map_err(|_| "deflate: truncated")?;
                if len != !nlen & 0xffff {
                    return Err("deflate: bad stored block".into());
                }
                let start = bits.pos + 4;
                out.extend_from_slice(data.get(start..start + len).ok_or("deflate: truncated")?);
                bits.pos = start + len;
            }
            1 => {
                let mut lengths = [8u8; 288];
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                let lit = Huffman::new(&lengths)?;
                let dist = Huffman::new(&[5u8; 30])?;
                codes(&mut bits, &mut out, &lit, &dist, size)?;
            }
            2 => {
                let nlit = bits.take(5)? as usize + 257;
                let ndist = bits.take(5)? as usize + 1;
                let nclen = bits.take(4)? as usize + 4;
                const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                let mut clen = [0u8; 19];
                for &i in &ORDER[..nclen] {
                    clen[i] = bits.take(3)? as u8;
                }
                let clen = Huffman::new(&clen)?;
                let mut lengths = vec![0u8; nlit + ndist];
                let mut i = 0;
                while i < lengths.len() {
                    let sym = clen.decode(&mut bits)?;
                    let (value, repeat) = match sym {
                        0..=15 => (sym as u8, 1),
                        16 => (*lengths.get(i.wrapping_sub(1)).ok_or("deflate: repeat with no length")?, 3 + bits.take(2)?),
                        17 => (0, 3 + bits.take(3)?),
                        _ => (0, 11 + bits.take(7)?),
                    };
                    let end = i + repeat as usize;
                    lengths.get_mut(i..end).ok_or("deflate: too many lengths")?.fill(value);
                    i = end;
                }
                if lengths[256] == 0 {
                    return Err("deflate: no end-of-block code".into());
                }
                let lit = Huffman::new(&lengths[..nlit])?;
                let dist = Huffman::new(&lengths[nlit..])?;
                codes(&mut bits, &mut out, &lit, &dist, size)?;
            }
            _ => return Err("deflate: bad block type".into()),
        }
        if out.len() > size {
            return Err("deflate: more data than the zip says".into());
        }
        if last {
            return Ok(out);
        }
    }
}

/// One Huffman-coded block: literals and (length, distance) copies.
fn codes(bits: &mut Bits, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, size: usize) -> Result<(), String> {
    loop {
        let sym = lit.decode(bits)? as usize;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Ok(()),
            _ => {
                let s = sym - 257;
                if s >= 29 {
                    return Err("deflate: bad length code".into());
                }
                let len = LEN_BASE[s] as usize + bits.take(LEN_EXTRA[s] as u32)? as usize;
                let d = dist.decode(bits)? as usize;
                if d >= 30 {
                    return Err("deflate: bad distance code".into());
                }
                let back = DIST_BASE[d] as usize + bits.take(DIST_EXTRA[d] as u32)? as usize;
                if back > out.len() {
                    return Err("deflate: distance too far back".into());
                }
                let from = out.len() - back;
                for k in 0..len {
                    out.push(out[from + k]);
                }
            }
        }
        if out.len() > size {
            return Err("deflate: more data than the zip says".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text the vectors below compress (zlib, raw DEFLATE, levels 0
    /// and 9, Z_FIXED for the fixed-code block).
    fn text() -> Vec<u8> {
        let mut x: u64 = 12345;
        (0..600)
            .map(|_| {
                x = (x * 1_103_515_245 + 12345) & 0x7fff_ffff;
                b"eeeeeetttaaoinshrdlu   \n"[((x >> 16) % 100 % 24) as usize]
            })
            .collect()
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    const FIXED: &str = "53284a494d55485148cc4bcd4fcc485548cccc4b2d4de14a4d4ccd54c82b2e4d4d4d4d4ce4cacf29514854000a6500a9d4d494d48c9cc492c4fca2c4d43c2e203fb1a4a4b424b524b5342735b304289b920fe415a566e62ba4a69480980aa925255c40c341baf3810a138b8b154a12b9328122a52081921485d2cc9292cc9cc4d4122037a338333527918b0b646e514949711e50615e62692ad0555cc520db8af2f3148a32148082a925408380ee073a22354f211348956626169764a4e4e4672aa416652a14e7732572a594a472e52b64021d09343c55a15421233515888014d01d400f2814291403499008d0c7a539204f6566a6005d0af40fd07140467131d07dc0d0005a08b443016412500d287c4a412100a48bf34b8a1381ae2949052b2b06066022c87d40ef290043962b532107685f6a6a0e504b094847228851520a744946b142aa424e6a514e716a5e4e29d89129c599392539c0f8001aa7c05502b1026867515131d04540ab81b1915f9c07f40230748b52419e026acce34a04b917e87420000607d0e61c60bc6500c34a210f14561940d7a72a949464941401cdcac8492d4dcc07890063012853920f5407341be8c4fca2d49c7ca0a732806ecc2bcac90086437e26305c7214528bc1a10d549f520af40e30bd1483221f08523280c6146500bd94920a00";
    const DYNAMIC: &str = "2592510ac4200c44ff3d45ae16704021289878ff7d76cbb26a1a933793dae99275f3a5ed43e673e9f626d7b49557927bdb51e64668b0485d23bc7c1fd76a9cbdea964a37348bb77d733a9adbd4eb6d4d558de2eff626d133adbc4d22f705aadb9d55335cc571e454786bafeea9ca45e2f22ba85abe6e672f3bc308aa28043f105a3659eef4acd1634fd39996bb79eba5b66d024971d9b521f163810301762cf97f1114df78a2e6ec90a207383699f0e1060de961af1239cf9ffb1c60cd5de9d094beb4c4407f7cc8339c6dd3827e5270a5de0d7f9bba908c3459e8446ac5fd207bcea8601e94b356ff16f43c2721a235d3d8b99080bb474f141757f3c70b3a0f76d03998dbc02b5bcfab01bdac6ad4a1d6085ddf2fc21478539b3c6a83b88f62236ac0b84e0c7cd8135fc2949fdbe4f78b1cbe977cc3e7e983326720a9eb07";

    #[test]
    fn inflates_stored_fixed_and_dynamic_blocks() {
        let text = text();
        assert_eq!(crc32(&text), 0x95af_a0cc);
        let mut stored = vec![0x01, 0x58, 0x02, 0xa7, 0xfd];
        stored.extend_from_slice(&text);
        assert_eq!(inflate(&stored, 600).unwrap(), text);
        assert_eq!(inflate(&hex(FIXED), 600).unwrap(), text);
        assert_eq!(inflate(&hex(DYNAMIC), 600).unwrap(), text);
    }

    #[test]
    fn damaged_streams_are_errors_not_panics() {
        let data = hex(DYNAMIC);
        for cut in [0, 1, 10, 100, data.len() - 1] {
            assert!(inflate(&data[..cut], 600).is_err(), "cut at {cut}");
        }
        assert!(inflate(&data, 100).is_err(), "longer than promised");
        let mut flipped = data.clone();
        flipped[40] ^= 0x55;
        let _ = inflate(&flipped, 600);
    }

    /// A zip with a text file, then the ROM, stored (method 0).
    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let local = zip.len() as u32;
            let crc = crc32(data);
            let head = |sig: &[u8], central: bool| {
                let mut h = sig.to_vec();
                if central {
                    h.extend_from_slice(&[20, 0]);
                }
                h.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                h.extend_from_slice(&crc.to_le_bytes());
                h.extend_from_slice(&(data.len() as u32).to_le_bytes());
                h.extend_from_slice(&(data.len() as u32).to_le_bytes());
                h.extend_from_slice(&(name.len() as u16).to_le_bytes());
                h.extend_from_slice(&[0, 0]);
                if central {
                    // Comment length, disk, internal and external attributes.
                    h.extend_from_slice(&[0; 10]);
                    h.extend_from_slice(&local.to_le_bytes());
                }
                h.extend_from_slice(name.as_bytes());
                h
            };
            zip.extend(head(b"PK\x03\x04", false));
            zip.extend_from_slice(data);
            central.extend(head(b"PK\x01\x02", true));
        }
        let at = zip.len() as u32;
        zip.extend_from_slice(&central);
        zip.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&(central.len() as u32).to_le_bytes());
        zip.extend_from_slice(&at.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        zip
    }

    fn fake_rom() -> Vec<u8> {
        let mut rom = vec![0u8; 0x2000];
        rom[0..4].copy_from_slice(b"SNES");
        rom
    }

    #[test]
    fn takes_the_first_snes_file_from_a_zip() {
        let rom = fake_rom();
        let zip = zip_of(&[("readme.txt", b"hello"), ("Game (USA).sfc", &rom)]);
        assert_eq!(unzip_rom(&zip).unwrap(), rom);
        // A copied image (.smc, with the 512-byte copier header) works too.
        let zip = zip_of(&[("Game (USA).SMC", &rom)]);
        assert_eq!(unzip_rom(&zip).unwrap(), rom);
        // A zip with no SNES image (only a .nes, say) is an error.
        assert!(unzip_rom(&zip_of(&[("readme.txt", b"hello"), ("other.nes", &rom)])).is_err());
        // A flipped byte fails the CRC check.
        let mut bad = zip_of(&[("Game.sfc", &rom)]);
        let at = bad.windows(4).position(|w| w == b"SNES").unwrap();
        bad[at] ^= 1;
        assert!(unzip_rom(&bad).unwrap_err().contains("CRC"));
    }

    #[test]
    fn read_takes_both_plain_and_zipped_files() {
        let rom = fake_rom();
        let dir = std::env::temp_dir().join(format!("ezsnes-romzip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.sfc");
        std::fs::write(&plain, &rom).unwrap();
        assert_eq!(read(&plain).unwrap(), rom);
        let zipped = dir.join("packed.zip");
        std::fs::write(&zipped, zip_of(&[("Game.sfc", &rom)])).unwrap();
        assert_eq!(read(&zipped).unwrap(), rom);
        std::fs::remove_dir_all(dir).ok();
    }
}
