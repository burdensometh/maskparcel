use super::{ Code, Fault, Result };

pub struct Reader<'a> {
    data: &'a [u8],
    base: u64,
    position: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], base: u64) -> Self {
        Self {
            data,
            base,
            position: 0,
        }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn offset(&self) -> u64 {
        self.base.saturating_add(self.position as u64)
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    pub fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        if count > self.remaining() {
            return Err(
                Fault::new(
                    Code::Truncated,
                    self.offset(),
                    format!("expected {count} bytes, {} remaining", self.remaining())
                )
            );
        }
        let start = self.position;
        self.position += count;
        Ok(&self.data[start..self.position])
    }

    pub fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut result = [0; N];
        result.copy_from_slice(self.take(N)?);
        Ok(result)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }

    pub fn zeroes(&mut self, count: usize) -> Result<()> {
        let offset = self.offset();
        if
            let Some(index) = self
                .take(count)?
                .iter()
                .position(|&byte| byte != 0)
        {
            return Err(
                Fault::new(Code::Canonical, offset + (index as u64), "reserved byte is nonzero")
            );
        }
        Ok(())
    }

    pub fn var_u32(&mut self) -> Result<u32> {
        let start = self.offset();
        let mut value = 0_u32;
        for i in 0..5 {
            let byte = self.u8()?;
            if i == 4 && (byte & 0xf0) != 0 {
                return Err(Fault::new(Code::Bounds, start, "varint exceeds u32"));
            }
            value |= u32::from(byte & 0x7f) << (7 * i);
            if (byte & 0x80) == 0 {
                if i > 0 && byte == 0 {
                    return Err(Fault::new(Code::Canonical, start, "overlong varint"));
                }
                return Ok(value);
            }
        }
        Err(Fault::new(Code::Bounds, start, "unterminated varint"))
    }

    pub fn finish(self) -> Result<()> {
        if self.remaining() == 0 {
            return Ok(());
        }
        Err(
            Fault::new(
                Code::Canonical,
                self.offset(),
                format!("{} trailing bytes", self.remaining())
            )
        )
    }
}

#[derive(Default)]
pub struct Writer {
    data: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    pub fn append(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }

    pub fn u8(&mut self, value: u8) {
        self.data.push(value);
    }

    pub fn u16(&mut self, value: u16) {
        self.append(&value.to_le_bytes());
    }

    pub fn u32(&mut self, value: u32) {
        self.append(&value.to_le_bytes());
    }

    pub fn i32(&mut self, value: i32) {
        self.append(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.append(&value.to_le_bytes());
    }

    pub fn i64(&mut self, value: i64) {
        self.append(&value.to_le_bytes());
    }

    pub fn var_u32(&mut self, mut value: u32) {
        while value >= 128 {
            self.u8(((value as u8) & 0x7f) | 0x80);
            value >>= 7;
        }
        self.u8(value as u8);
    }
}

pub struct BitReader<'a> {
    bytes: &'a [u8],
    base: u64,
    cursor: usize,
    end: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8], bit_length: usize, base: u64) -> Result<Self> {
        let expected = bit_length.div_ceil(8);
        if bytes.len() != expected {
            return Err(
                Fault::new(
                    Code::Layout,
                    base,
                    format!("expected {expected} packed bytes, found {}", bytes.len())
                )
            );
        }
        let final_bits = bit_length % 8;
        if final_bits != 0 && (bytes[expected - 1] >> final_bits) != 0 {
            return Err(
                Fault::new(Code::Canonical, base + ((expected - 1) as u64), "nonzero padding bits")
            );
        }
        Ok(Self {
            bytes,
            base,
            cursor: 0,
            end: bit_length,
        })
    }

    pub fn read(&mut self, width: u8) -> Result<u8> {
        let width = usize::from(width);
        if width > 8 || width > self.end - self.cursor {
            return Err(
                Fault::new(
                    Code::Bounds,
                    self.base + ((self.cursor / 8) as u64),
                    "bit cursor out of range"
                )
            );
        }
        let mut result = 0;
        for output_bit in 0..width {
            let bit = (self.bytes[self.cursor / 8] >> self.cursor % 8) & 1;
            result |= bit << output_bit;
            self.cursor += 1;
        }
        Ok(result)
    }
}

#[derive(Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bit_count: usize,
}

impl BitWriter {
    pub fn write(&mut self, value: u8, width: u8) -> Result<()> {
        if width > 8 || u16::from(value) >= 1_u16 << width {
            return Err(
                Fault::new(
                    Code::Bounds,
                    (self.bit_count / 8) as u64,
                    "value does not fit bit width"
                )
            );
        }
        for source_bit in 0..width {
            if self.bit_count % 8 == 0 {
                self.bytes.push(0);
            }
            let bit = (value >> source_bit) & 1;
            self.bytes[self.bit_count / 8] |= bit << self.bit_count % 8;
            self.bit_count += 1;
        }
        Ok(())
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.bytes
    }
}
