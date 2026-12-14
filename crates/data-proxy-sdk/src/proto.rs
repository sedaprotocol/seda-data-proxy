//! Minimal protobuf wire codec mirroring protobufjs' `Reader`/`Writer` as used by ts-proto generated code.
//! Errors are the thrown JS errors stringified (e.g. `"RangeError: index out of range: 3 + 10 > 5"`).

pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pub pos: usize,
    pub len: usize,
}

const RECURSION_LIMIT: u32 = 100;

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0, len: buf.len() }
    }

    fn index_out_of_range(&self, write_length: usize) -> String {
        let write_length = if write_length == 0 { 1 } else { write_length };
        format!("RangeError: index out of range: {} + {} > {}", self.pos, write_length, self.len)
    }

    /// `this.buf[this.pos]`; out of range reads are `undefined`.
    fn at(&self, pos: usize) -> Option<u8> {
        self.buf.get(pos).copied()
    }

    pub fn uint32(&mut self) -> Result<u32, String> {
        let mut value: u32 = 0;
        for i in 0..5u32 {
            let byte = self.at(self.pos);
            // `undefined & 127` is 0 and `undefined < 128` is false.
            let bits = byte.unwrap_or(0) as u32;
            if i < 4 {
                value |= (bits & 127) << (7 * i);
            } else {
                value |= (bits & 15) << 28;
            }
            self.pos += 1;
            if matches!(byte, Some(b) if b < 128) {
                return Ok(value);
            }
        }
        self.pos += 5;
        if self.pos > self.len {
            self.pos = self.len;
            return Err(self.index_out_of_range(10));
        }
        Ok(value)
    }

    fn read_long_varint(&mut self) -> Result<(u32, u32), String> {
        let mut lo: u32 = 0;
        let mut hi: u32 = 0;
        let remaining = |r: &Self| r.len as isize - r.pos as isize;
        let byte = |r: &Self| r.at(r.pos).unwrap_or(0) as u32;
        let terminates = |r: &Self| matches!(r.at(r.pos), Some(b) if b < 128);

        if remaining(self) > 4 {
            for i in 0..4 {
                lo |= (byte(self) & 127) << (i * 7);
                let done = terminates(self);
                self.pos += 1;
                if done {
                    return Ok((lo, hi));
                }
            }
            lo |= (byte(self) & 127) << 28;
            hi |= (byte(self) & 127) >> 4;
            let done = terminates(self);
            self.pos += 1;
            if done {
                return Ok((lo, hi));
            }
        } else {
            for i in 0..3 {
                if self.pos >= self.len {
                    return Err(self.index_out_of_range(0));
                }
                lo |= (byte(self) & 127) << (i * 7);
                let done = terminates(self);
                self.pos += 1;
                if done {
                    return Ok((lo, hi));
                }
            }
            lo |= (byte(self) & 127) << 21;
            self.pos += 1;
            return Ok((lo, hi));
        }

        let checked = remaining(self) <= 4;
        for i in 0..5 {
            if checked && self.pos >= self.len {
                return Err(self.index_out_of_range(0));
            }
            hi |= (byte(self) & 127).wrapping_shl(i * 7 + 3);
            let done = terminates(self);
            self.pos += 1;
            if done {
                return Ok((lo, hi));
            }
        }
        Err("Error: invalid varint encoding".into())
    }

    pub fn int64(&mut self) -> Result<i64, String> {
        let (lo, hi) = self.read_long_varint()?;
        Ok((((hi as u64) << 32) | lo as u64) as i64)
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], String> {
        let length = self.uint32()? as usize;
        let start = self.pos;
        let end = start + length;
        if end > self.len {
            return Err(self.index_out_of_range(length));
        }
        self.pos += length;
        Ok(&self.buf[start..end])
    }

    pub fn string(&mut self) -> Result<String, String> {
        let bytes = self.bytes()?;
        Ok(utf8_read(bytes))
    }

    fn skip(&mut self, length: Option<usize>) -> Result<(), String> {
        match length {
            Some(length) => {
                if self.pos + length > self.len {
                    return Err(self.index_out_of_range(length));
                }
                self.pos += length;
            }
            None => loop {
                if self.pos >= self.len {
                    return Err(self.index_out_of_range(0));
                }
                let b = self.buf[self.pos];
                self.pos += 1;
                if b & 128 == 0 {
                    break;
                }
            },
        }
        Ok(())
    }

    pub fn skip_type(&mut self, wire_type: u32, depth: u32) -> Result<(), String> {
        if depth > RECURSION_LIMIT {
            return Err("Error: maximum nesting depth exceeded".into());
        }
        match wire_type {
            0 => self.skip(None),
            1 => self.skip(Some(8)),
            2 => {
                let length = self.uint32()? as usize;
                self.skip(Some(length))
            }
            3 => loop {
                let wt = self.uint32()? & 7;
                if wt == 4 {
                    return Ok(());
                }
                self.skip_type(wt, depth + 1)?;
            },
            5 => self.skip(Some(4)),
            other => Err(format!("Error: invalid wire type {} at offset {}", other, self.pos)),
        }
    }

    /// The ts-proto `decode` loop: `field` returns `true` when it consumed the field for `tag`.
    pub fn decode_message(
        &mut self,
        length: Option<usize>,
        mut field: impl FnMut(&mut Self, u32) -> Result<bool, String>,
    ) -> Result<(), String> {
        let end = match length {
            None => self.len,
            Some(length) => self.pos + length,
        };
        while self.pos < end {
            let tag = self.uint32()?;
            if field(self, tag)? {
                continue;
            }
            if tag & 7 == 4 || tag == 0 {
                break;
            }
            self.skip_type(tag & 7, 0)?;
        }
        Ok(())
    }

    /// `X.decode(reader, reader.uint32())` for an embedded message.
    pub fn embedded<T>(&mut self, decode: impl FnOnce(&mut Self, usize) -> Result<T, String>) -> Result<T, String> {
        let length = self.uint32()? as usize;
        decode(self, length)
    }
}

/// `@protobufjs/utf8` `read`: non-validating decoder producing UTF-16 code units.
fn utf8_read(buffer: &[u8]) -> String {
    const REPLACEMENT: u16 = 0xFFFD;
    let at = |i: usize| buffer.get(i).copied().unwrap_or(0) as u32;
    let mut units: Vec<u16> = Vec::with_capacity(buffer.len());
    let mut start = 0usize;
    let end = buffer.len();
    while start < end {
        let t = at(start);
        start += 1;
        if t <= 0x7F {
            units.push(t as u16);
        } else if (0xC0..0xE0).contains(&t) {
            let c2 = ((t & 0x1F) << 6) | (at(start) & 0x3F);
            start += 1;
            units.push(if c2 >= 0x80 { c2 as u16 } else { REPLACEMENT });
        } else if (0xE0..0xF0).contains(&t) {
            let c3 = ((t & 0xF) << 12) | ((at(start) & 0x3F) << 6) | (at(start + 1) & 0x3F);
            start += 2;
            units.push(if c3 >= 0x800 { c3 as u16 } else { REPLACEMENT });
        } else if t >= 0xF0 {
            let t2 = ((t & 7) << 18) | ((at(start) & 0x3F) << 12) | ((at(start + 1) & 0x3F) << 6) | (at(start + 2) & 0x3F);
            start += 3;
            if !(0x10000..=0x10FFFF).contains(&t2) {
                units.push(REPLACEMENT);
            } else {
                let t2 = t2 - 0x10000;
                units.push((0xD800 + (t2 >> 10)) as u16);
                units.push((0xDC00 + (t2 & 0x3FF)) as u16);
            }
        }
    }
    String::from_utf16_lossy(&units)
}

#[derive(Default)]
pub(crate) struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    pub fn bytes_field(&mut self, field: u32, data: &[u8]) {
        self.varint(((field << 3) | 2) as u64);
        self.varint(data.len() as u64);
        self.buf.extend_from_slice(data);
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uint32_out_of_range_matches_protobufjs() {
        let mut r = Reader::new(&[0x80]);
        assert_eq!(r.uint32().unwrap_err(), "RangeError: index out of range: 1 + 10 > 1");
    }

    #[test]
    fn bytes_out_of_range_matches_protobufjs() {
        let mut r = Reader::new(&[0x0a, 0x05, b'a']);
        r.uint32().unwrap();
        assert_eq!(r.string().unwrap_err(), "RangeError: index out of range: 2 + 5 > 3");
    }

    #[test]
    fn invalid_wire_type() {
        let mut r = Reader::new(&[0x0e]);
        let err = r.decode_message(None, |_, _| Ok(false)).unwrap_err();
        assert_eq!(err, "Error: invalid wire type 6 at offset 1");
    }

    #[test]
    fn int64_negative() {
        let mut w = Writer::new();
        w.varint(-5i64 as u64);
        let buf = w.finish();
        assert_eq!(Reader::new(&buf).int64().unwrap(), -5);
        assert_eq!(Reader::new(&[0x96, 0x01]).int64().unwrap(), 150);
    }

    #[test]
    fn utf8_read_valid_and_invalid() {
        assert_eq!(utf8_read("héllo €𝄞".as_bytes()), "héllo €𝄞");
        assert_eq!(utf8_read(&[0xC0, 0x80]), "\u{FFFD}");
        assert_eq!(utf8_read(&[0x80, b'a']), "a");
    }
}
