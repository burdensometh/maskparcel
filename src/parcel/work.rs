use crate::bits::{ Code, Fault, Result };

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeWork {
    ceiling: u64,
    used: u64,
}

impl DecodeWork {
    pub fn new(ceiling: u64) -> Self {
        Self { ceiling, used: 0 }
    }

    pub fn used(self) -> u64 {
        self.used
    }

    pub fn remaining(self) -> u64 {
        self.ceiling - self.used
    }

    pub fn charge(&mut self, cells: u64, offset: u64) -> Result<()> {
        if cells > self.remaining() {
            return Err(
                Fault::new(
                    Code::Limit,
                    offset,
                    format!(
                        "decode work needs {cells} cells with {} of {} available",
                        self.remaining(),
                        self.ceiling
                    )
                )
            );
        }
        self.used += cells;
        Ok(())
    }
}
