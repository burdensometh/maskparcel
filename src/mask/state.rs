use crate::bits::{ cap, Code, Fault, Result };

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum Quality {
    Present = 0,
    Sensor = 1,
    Dropped = 2,
    Suppressed = 3,
}

impl Quality {
    pub const ALL: [Self; 4] = [Self::Present, Self::Sensor, Self::Dropped, Self::Suppressed];

    pub fn from_ordinal(value: u8, offset: u64) -> Result<Self> {
        Self::ALL.get(usize::from(value))
            .copied()
            .ok_or_else(|| { Fault::new(Code::Canonical, offset, "unknown quality ordinal") })
    }

    pub fn from_letter(byte: u8, offset: u64) -> Result<Self> {
        match byte {
            b'P' => Ok(Self::Present),
            b'S' => Ok(Self::Sensor),
            b'D' => Ok(Self::Dropped),
            b'O' => Ok(Self::Suppressed),
            _ => Err(Fault::new(Code::Input, offset, "mask symbols must be P, S, D or O")),
        }
    }

    pub fn ordinal(self) -> u8 {
        self as u8
    }

    pub fn symbol(self) -> char {
        match self {
            Self::Present => 'P',
            Self::Sensor => 'S',
            Self::Dropped => 'D',
            Self::Suppressed => 'O',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Sensor => "sensor",
            Self::Dropped => "dropped",
            Self::Suppressed => "suppressed",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tally {
    counts: [usize; 4],
}

impl Tally {
    pub fn add(&mut self, quality: Quality) {
        self.counts[usize::from(quality.ordinal())] += 1;
    }

    pub fn add_batch(&mut self, other: &Self) {
        for quality in Quality::ALL {
            let slot = usize::from(quality.ordinal());
            self.counts[slot] += other.counts[slot];
        }
    }

    pub fn get(self, quality: Quality) -> usize {
        self.counts[usize::from(quality.ordinal())]
    }

    pub fn total(self) -> usize {
        self.counts.iter().sum()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mask {
    states: Vec<Quality>,
    tally: Tally,
}

impl Mask {
    pub fn new(states: Vec<Quality>) -> Self {
        let mut tally = Tally::default();
        for &state in &states {
            tally.add(state);
        }
        Self { states, tally }
    }

    pub fn parse(text: &str, maximum: usize, offset: u64) -> Result<Self> {
        cap(text.len(), maximum, offset, "mask cells")?;
        let mut result = Vec::with_capacity(text.len());
        for (position, byte) in text.bytes().enumerate() {
            result.push(Quality::from_letter(byte, offset + (position as u64))?);
        }
        Ok(Self::new(result))
    }

    pub fn states(&self) -> &[Quality] {
        &self.states
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    pub fn tally(&self) -> Tally {
        self.tally
    }

    pub fn present(&self) -> usize {
        self.tally.get(Quality::Present)
    }

    pub fn text(&self) -> String {
        self.states
            .iter()
            .map(|state| state.symbol())
            .collect()
    }
}
