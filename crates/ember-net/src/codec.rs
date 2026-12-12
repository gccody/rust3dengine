//! Little-endian byte writing and bounds-checked reading for packets and
//! messages. Everything read from the network is untrusted: every read
//! checks the remaining length and returns [`CodecError`] instead of
//! panicking, and lengths are capped before anything is allocated.

/// A malformed or truncated buffer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// The buffer ended before the value did.
    #[error("the data ends too early")]
    Truncated,
    /// A length prefix larger than allowed.
    #[error("a length of {0} is more than allowed")]
    TooLong(usize),
    /// A string that is not UTF-8.
    #[error("a text is not valid UTF-8")]
    BadText,
    /// Any other invalid value.
    #[error("{0}")]
    Invalid(String),
}

/// Appends values to a byte buffer.
#[derive(Debug, Default, Clone)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// An empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty writer with room for `n` bytes.
    pub fn with_capacity(n: usize) -> Self {
        Self {
            buf: Vec::with_capacity(n),
        }
    }

    /// Bytes written so far.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Nothing written yet?
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The bytes written.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// The bytes written, borrowed.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// One byte.
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    /// A little-endian `u16`.
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    /// A little-endian `u32`.
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    /// A little-endian `u64`.
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    /// A little-endian `f32`.
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    /// A little-endian `f64`.
    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    /// Raw bytes, without a length.
    pub fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }

    /// Bytes with a `u32` length prefix.
    pub fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.raw(bytes)
    }

    /// A string with a `u16` length prefix (cut at 65535 bytes, on a
    /// character boundary).
    pub fn str(&mut self, s: &str) -> &mut Self {
        let mut end = s.len().min(usize::from(u16::MAX));
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.raw(&s.as_bytes()[..end])
    }
}

/// Reads values from a byte slice, failing on truncation.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Reads `buf` from its start.
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Bytes not read yet.
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Everything not read yet (consumes it).
    pub fn rest(&mut self) -> &'a [u8] {
        let r = &self.buf[self.pos..];
        self.pos = self.buf.len();
        r
    }

    /// The next `n` bytes.
    ///
    /// # Errors
    /// Fewer than `n` bytes remain.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        if self.remaining() < n {
            return Err(CodecError::Truncated);
        }
        let r = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(r)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], CodecError> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    /// One byte.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }

    /// A little-endian `u16`.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// A little-endian `u32`.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// A little-endian `u64`.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn u64(&mut self) -> Result<u64, CodecError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// A little-endian `f32`.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn f32(&mut self) -> Result<f32, CodecError> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    /// A little-endian `f64`.
    ///
    /// # Errors
    /// The buffer is exhausted.
    pub fn f64(&mut self) -> Result<f64, CodecError> {
        Ok(f64::from_le_bytes(self.array()?))
    }

    /// Bytes with a `u32` length prefix of at most `max`.
    ///
    /// # Errors
    /// Truncated, or longer than `max`.
    pub fn bytes(&mut self, max: usize) -> Result<&'a [u8], CodecError> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(CodecError::TooLong(n));
        }
        self.take(n)
    }

    /// A string with a `u16` length prefix of at most `max` bytes.
    ///
    /// # Errors
    /// Truncated, longer than `max`, or not UTF-8.
    pub fn str(&mut self, max: usize) -> Result<&'a str, CodecError> {
        let n = usize::from(self.u16()?);
        if n > max {
            return Err(CodecError::TooLong(n));
        }
        std::str::from_utf8(self.take(n)?).map_err(|_| CodecError::BadText)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_kind() {
        let mut w = Writer::new();
        w.u8(7)
            .u16(300)
            .u32(70_000)
            .u64(u64::MAX - 3)
            .f32(1.5)
            .f64(-2.25)
            .str("héllo")
            .bytes(&[1, 2, 3]);
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u16().unwrap(), 300);
        assert_eq!(r.u32().unwrap(), 70_000);
        assert_eq!(r.u64().unwrap(), u64::MAX - 3);
        assert_eq!(r.f32().unwrap(), 1.5);
        assert_eq!(r.f64().unwrap(), -2.25);
        assert_eq!(r.str(64).unwrap(), "héllo");
        assert_eq!(r.bytes(8).unwrap(), &[1, 2, 3]);
        assert_eq!(r.remaining(), 0);
        assert_eq!(r.u8(), Err(CodecError::Truncated));
    }

    #[test]
    fn rejects_hostile_lengths_and_text() {
        let mut w = Writer::new();
        w.u32(u32::MAX);
        let b = w.into_bytes();
        assert_eq!(
            Reader::new(&b).bytes(1024),
            Err(CodecError::TooLong(u32::MAX as usize))
        );
        let mut w = Writer::new();
        w.u16(4).raw(&[0xff, 0xfe, 0xfd, 0xfc]);
        let b = w.into_bytes();
        assert_eq!(Reader::new(&b).str(16), Err(CodecError::BadText));
        let mut w = Writer::new();
        w.u16(10).raw(b"abc");
        let b = w.into_bytes();
        assert_eq!(Reader::new(&b).str(16), Err(CodecError::Truncated));
    }

    #[test]
    fn long_strings_are_cut_on_a_character_boundary() {
        let s = "é".repeat(40_000);
        let mut w = Writer::new();
        w.str(&s);
        let b = w.into_bytes();
        let got = Reader::new(&b).str(usize::MAX).unwrap();
        assert!(got.len() <= 65_535 && s.starts_with(got));
    }
}
