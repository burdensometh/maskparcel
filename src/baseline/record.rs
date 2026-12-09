use super::cycle::Cycle;
use crate::bits::{ cap, u32_of, Code, Fault, Limits, Reader, Result, Writer };
use crate::mask::{ pack, unpack, Mask };

pub const IDENTITY_BYTES: usize = 16;
/// Periodic records add u32 period and u32 phase after the common header.
pub const CYCLE_BYTES: usize = IDENTITY_BYTES + 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    pub group: u16,
    pub width: u16,
    pub ticks: u32,
}

impl Geometry {
    pub fn cells(self, limits: &Limits, offset: u64) -> Result<usize> {
        if self.group == 0 || self.width == 0 || self.ticks == 0 {
            return Err(
                Fault::new(Code::Layout, offset, "baseline group, width and ticks must be positive")
            );
        }
        cap(self.ticks as usize, limits.ticks, offset, "baseline ticks")?;
        let cells = usize
            ::from(self.width)
            .checked_mul(self.ticks as usize)
            .ok_or_else(|| Fault::new(Code::Bounds, offset, "baseline cell count overflow"))?;
        cap(cells, limits.cells, offset, "baseline cells")?;
        Ok(cells)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub id: u32,
    pub geometry: Geometry,
    /// None selects the fixed-length baseline whose mask matches a whole
    /// consumer. Some cycle repeats a stored period from an explicit phase.
    pub cycle: Option<Cycle>,
}

#[derive(Clone, Debug)]
pub struct Reference {
    pub identity: Identity,
    pub mask: Mask,
}

impl Reference {
    pub fn new(identity: Identity, mask: Mask, limits: &Limits) -> Result<Self> {
        if identity.id == 0 {
            return Err(Fault::new(Code::Layout, 0, "baseline number must be positive"));
        }
        let geometry = identity.geometry;
        let width = usize::from(geometry.width);
        let expected = match identity.cycle {
            Some(cycle) => {
                let period = Cycle::new(cycle.period, cycle.phase, limits, 0)?;
                let rows = (period.period as usize).checked_mul(width).ok_or_else(|| {
                    Fault::new(Code::Bounds, 0, "periodic baseline cell count overflow")
                })?;
                cap(rows, limits.cells, 0, "baseline cells")?;
                rows
            }
            None => geometry.cells(limits, 0)?,
        };
        if mask.len() != expected {
            return Err(Fault::new(Code::Layout, 0, "baseline mask has the wrong cell count"));
        }
        Ok(Self { identity, mask })
    }
}

fn read_common(bytes: &[u8], offset: u64) -> Result<(u32, Geometry, usize)> {
    let mut read = Reader::new(bytes, offset);
    let id = read.u32()?;
    if id == 0 {
        return Err(Fault::new(Code::Layout, offset, "baseline number is zero"));
    }
    let group = read.u16()?;
    let width = read.u16()?;
    let ticks = read.u32()?;
    let length = read.u32()? as usize;
    let geometry = Geometry { group, width, ticks };
    Ok((id, geometry, length))
}

/// Reads just enough of a frame body to index the baseline. The common 16-byte
/// header's final word is the packed mask length; a fixed baseline therefore
/// fills exactly `16 + mask_len` bytes, while a periodic baseline needs eight
/// more bytes for its period and phase.
pub fn read_identity(bytes: &[u8], offset: u64, limits: &Limits) -> Result<(Identity, usize)> {
    let (id, geometry, length) = read_common(bytes, offset)?;
    let fixed_total = IDENTITY_BYTES
        .checked_add(length)
        .ok_or_else(|| Fault::new(Code::Bounds, offset, "baseline length overflow"))?;
    let is_periodic = match bytes.len().cmp(&fixed_total) {
        std::cmp::Ordering::Equal => false,
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset,
                    "baseline frame is shorter than its declared mask"
                )
            );
        }
    };
    let cycle = if is_periodic {
        if bytes.len() < CYCLE_BYTES {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset,
                    "baseline frame is too short for its period and phase header"
                )
            );
        }
        let mut read = Reader::new(bytes, offset);
        read.take(IDENTITY_BYTES)?;
        let period = read.u32()?;
        let phase = read.u32()?;
        Some(Cycle::new(period, phase, limits, offset + (IDENTITY_BYTES as u64))?)
    } else {
        None
    };
    Ok((Identity { id, geometry, cycle }, length))
}

pub fn read_reference(data: &[u8], offset: u64, limits: &Limits) -> Result<Reference> {
    let (identity, length) = read_identity(data, offset, limits)?;
    let header = if identity.cycle.is_some() { CYCLE_BYTES } else { IDENTITY_BYTES };
    let width = usize::from(identity.geometry.width);
    let cells = match identity.cycle {
        Some(cycle) => {
            let cycle = Cycle::new(cycle.period, cycle.phase, limits, offset + 16)?;
            (cycle.period as usize)
                .checked_mul(width)
                .ok_or_else(|| Fault::new(Code::Bounds, offset, "periodic baseline cells overflow"))?
        }
        None => identity.geometry.cells(limits, offset + 4)?,
    };
    cap(cells, limits.cells, offset, "baseline cells")?;
    let mut read = Reader::new(data, offset);
    read.take(header)?;
    let origin = read.offset();
    let mask = unpack(read.take(length)?, cells, origin)?;
    read.finish()?;
    Ok(Reference { identity, mask })
}

pub fn encode_reference(reference: &Reference, limits: &Limits) -> Result<Vec<u8>> {
    let identity = reference.identity;
    let width = usize::from(identity.geometry.width);
    let expected = match identity.cycle {
        Some(cycle) => {
            let cycle = Cycle::new(cycle.period, cycle.phase, limits, 0)?;
            (cycle.period as usize).checked_mul(width).ok_or_else(|| {
                Fault::new(Code::Bounds, 0, "periodic baseline cell count overflow")
            })?
        }
        None => identity.geometry.cells(limits, 0)?,
    };
    if identity.id == 0 || expected != reference.mask.len() {
        return Err(Fault::new(Code::Layout, 0, "invalid baseline reference"));
    }
    let packed = pack(&reference.mask)?;
    let geometry = identity.geometry;
    let mut write = Writer::new();
    write.u32(identity.id);
    write.u16(geometry.group);
    write.u16(geometry.width);
    write.u32(geometry.ticks);
    write.u32(u32_of(packed.len(), 12, "baseline packed length")?);
    if let Some(cycle) = identity.cycle {
        let cycle = Cycle::new(cycle.period, cycle.phase, limits, 16)?;
        write.u32(cycle.period);
        write.u32(cycle.phase);
    }
    write.append(&packed);
    Ok(write.into_vec())
}
