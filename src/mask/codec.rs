use super::{ Mask, Quality };
use crate::bits::{ u32_of, BitReader, BitWriter, Code, Fault, Reader, Result, Writer };

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Codec {
    Packed = 0,
    Runs = 1,
    DeltaRuns = 2,
}

impl Codec {
    pub fn from_byte(value: u8, offset: u64) -> Result<Self> {
        match value {
            0 => Ok(Self::Packed),
            1 => Ok(Self::Runs),
            2 => Ok(Self::DeltaRuns),
            _ => Err(Fault::new(Code::Layout, offset, "unknown group codec")),
        }
    }

    pub fn uses_baseline(self) -> bool {
        self == Self::DeltaRuns
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Packed => "packed",
            Self::Runs => "runs",
            Self::DeltaRuns => "delta-runs",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preference {
    Auto,
    Packed,
    Runs,
    Baseline(u32),
}

impl Preference {
    pub fn parse(name: &str, offset: u64) -> Result<Self> {
        match name {
            "auto" => Ok(Self::Auto),
            "raw" => Ok(Self::Packed),
            "rle" => Ok(Self::Runs),
            other => {
                let id = other
                    .strip_prefix("ref:")
                    .and_then(|key| key.parse::<u32>().ok())
                    .filter(|&key| key != 0);
                id.map(Self::Baseline).ok_or_else(|| {
                    Fault::new(Code::Input, offset, "use auto, raw, rle or ref:<id>")
                })
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Encoded {
    pub codec: Codec,
    pub bytes: Vec<u8>,
}

pub fn pack(mask: &Mask) -> Result<Vec<u8>> {
    let mut writer = BitWriter::default();
    for &state in mask.states() {
        writer.write(state.ordinal(), 2)?;
    }
    Ok(writer.into_vec())
}

pub fn unpack(bytes: &[u8], cells: usize, offset: u64) -> Result<Mask> {
    let width = cells
        .checked_mul(2)
        .ok_or_else(|| Fault::new(Code::Bounds, offset, "packed mask size overflow"))?;
    let mut reader = BitReader::new(bytes, width, offset)?;
    let mut states = Vec::with_capacity(cells);
    for index in 0..cells {
        states.push(Quality::from_ordinal(reader.read(2)?, offset + ((index / 4) as u64))?);
    }
    Ok(Mask::new(states))
}

fn encode_runs(symbols: impl IntoIterator<Item = u8>) -> Result<Vec<u8>> {
    let mut out = Writer::new();
    let mut active = None;
    let mut count = 0_usize;
    for symbol in symbols {
        if active == Some(symbol) {
            count += 1;
            continue;
        }
        if let Some(previous) = active {
            out.u8(previous);
            out.var_u32(u32_of(count, 0, "mask run")?);
        }
        active = Some(symbol);
        count = 1;
    }
    if let Some(last) = active {
        out.u8(last);
        out.var_u32(u32_of(count, 0, "mask run")?);
    }
    Ok(out.into_vec())
}

fn matching_baseline(base: Option<&Mask>, cells: usize, offset: u64) -> Result<&Mask> {
    let base = base.ok_or_else(|| Fault::new(Code::Reference, offset, "baseline required"))?;
    if base.len() != cells {
        return Err(
            Fault::new(
                Code::Reference,
                offset,
                format!("baseline has {} cells; group needs {cells}", base.len())
            )
        );
    }
    Ok(base)
}

pub fn encode(mask: &Mask, preference: Preference, base: Option<&Mask>) -> Result<Encoded> {
    let ordinals = ||
        mask
            .states()
            .iter()
            .map(|state| state.ordinal());
    let (codec, bytes) = match preference {
        Preference::Packed => (Codec::Packed, pack(mask)?),
        Preference::Runs => (Codec::Runs, encode_runs(ordinals())?),
        Preference::Baseline(_) => {
            let reference = matching_baseline(base, mask.len(), 0)?;
            let delta = ordinals()
                .zip(reference.states())
                .map(|(state, previous)| { state ^ previous.ordinal() });
            (Codec::DeltaRuns, encode_runs(delta)?)
        }
        Preference::Auto => {
            let packed = pack(mask)?;
            let runs = encode_runs(ordinals())?;
            if runs.len() < packed.len() {
                (Codec::Runs, runs)
            } else {
                (Codec::Packed, packed)
            }
        }
    };
    Ok(Encoded { codec, bytes })
}

pub fn decode(
    codec: Codec,
    bytes: &[u8],
    cells: usize,
    base: Option<&Mask>,
    offset: u64
) -> Result<Mask> {
    let reference = match codec {
        Codec::Packed => {
            return unpack(bytes, cells, offset);
        }
        Codec::Runs => None,
        Codec::DeltaRuns => Some(matching_baseline(base, cells, offset)?),
    };
    let mut reader = Reader::new(bytes, offset);
    let mut states = Vec::with_capacity(cells);
    let mut previous = None;
    while states.len() < cells {
        let start = reader.offset();
        let symbol = reader.u8()?;
        let quality = Quality::from_ordinal(symbol, start)?;
        if previous == Some(symbol) {
            return Err(Fault::new(Code::Canonical, start, "adjacent runs contain the same symbol"));
        }
        let count = reader.var_u32()? as usize;
        let first = states.len();
        if count == 0 || count > cells - first {
            return Err(Fault::new(Code::Bounds, start, "run length does not fit mask geometry"));
        }
        if let Some(base) = reference {
            for old_state in &base.states()[first..first + count] {
                states.push(Quality::from_ordinal(symbol ^ old_state.ordinal(), start)?);
            }
        } else {
            states.resize(first + count, quality);
        }
        previous = Some(symbol);
    }
    reader.finish()?;
    Ok(Mask::new(states))
}
