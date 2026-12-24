//! Binary save-state encoding: a little-endian writer and reader with bounds
//! checking. Every hardware block serializes itself through these two types.

/// Little-endian writer for save states.
pub struct Writer {
    pub bytes: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self { bytes: Vec::new() }
    }
    pub fn u8(&mut self, v: u8) {
        self.bytes.push(v);
    }
    pub fn bool(&mut self, v: bool) {
        self.bytes.push(v as u8);
    }
    pub fn u16(&mut self, v: u16) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.bytes.extend_from_slice(b);
    }
    /// A run of `u16`s; the same bytes as `u16` on each, in one block.
    pub fn u16s(&mut self, values: &[u16]) {
        let at = self.bytes.len();
        self.bytes.resize(at + values.len() * 2, 0);
        for (out, v) in self.bytes[at..].as_chunks_mut().0.iter_mut().zip(values) {
            *out = v.to_le_bytes();
        }
    }
    /// A run of `u32`s; the same bytes as `u32` on each, in one block.
    pub fn u32s(&mut self, values: &[u32]) {
        let at = self.bytes.len();
        self.bytes.resize(at + values.len() * 4, 0);
        for (out, v) in self.bytes[at..].as_chunks_mut().0.iter_mut().zip(values) {
            *out = v.to_le_bytes();
        }
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounds-checked little-endian reader.
pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.at + n > self.data.len() {
            return Err(format!("state truncated at {:#x} (need {n} bytes)", self.at));
        }
        let s = &self.data[self.at..self.at + n];
        self.at += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    pub fn bool(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }
    pub fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        self.take(n)
    }
    /// Reject trailing garbage, so a state can only come from this version.
    pub fn finish(&self) -> Result<(), String> {
        if self.at != self.data.len() {
            return Err(format!("state has {} trailing bytes", self.data.len() - self.at));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut w = Writer::new();
        w.u8(0x12);
        w.u16(0x3456);
        w.u32(0x789ABCDE);
        w.u64(0x0123456789ABCDEF);
        w.bool(true);
        w.bytes(&[1, 2, 3]);
        w.u16s(&[0x0102, 0x0304]);
        w.u32s(&[0x05060708]);
        let mut r = Reader::new(&w.bytes);
        assert_eq!(r.u8().unwrap(), 0x12);
        assert_eq!(r.u16().unwrap(), 0x3456);
        assert_eq!(r.u32().unwrap(), 0x789ABCDE);
        assert_eq!(r.u64().unwrap(), 0x0123456789ABCDEF);
        assert!(r.bool().unwrap());
        assert_eq!(r.bytes(3).unwrap(), &[1, 2, 3]);
        assert_eq!(r.u16().unwrap(), 0x0102);
        assert_eq!(r.u16().unwrap(), 0x0304);
        assert_eq!(r.u32().unwrap(), 0x05060708);
        r.finish().unwrap();
    }

    #[test]
    fn truncated_is_an_error() {
        let mut w = Writer::new();
        w.u32(1);
        let mut r = Reader::new(&w.bytes[..2]);
        assert!(r.u32().is_err());
    }
}
