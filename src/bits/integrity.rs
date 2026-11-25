const POLYNOMIAL: u32 = 0xedb8_8320;

const fn lookup_table() -> [u32; 256] {
    let mut result = [0; 256];
    let mut entry = 0;
    while entry < result.len() {
        let mut value = entry as u32;
        let mut bit = 0;
        while bit < 8 {
            let carry = value & 1;
            value >>= 1;
            if carry != 0 {
                value ^= POLYNOMIAL;
            }
            bit += 1;
        }
        result[entry] = value;
        entry += 1;
    }
    result
}

const TABLE: [u32; 256] = lookup_table();

pub struct Checksum(u32);

impl Default for Checksum {
    fn default() -> Self {
        Self(u32::MAX)
    }
}

impl Checksum {
    pub fn update(&mut self, input: &[u8]) {
        for &byte in input {
            let index = (self.0 ^ u32::from(byte)) & 0xff;
            self.0 = TABLE[index as usize] ^ (self.0 >> 8);
        }
    }

    pub fn finish(self) -> u32 {
        !self.0
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    let mut state = Checksum::default();
    state.update(bytes);
    state.finish()
}
