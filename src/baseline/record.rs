use crate::bits::{ cap, u32_of, Code, Fault, Limits, Reader, Result, Writer };
use crate::mask::{ pack, unpack, Mask };

pub const IDENTITY_BYTES: usize = 16;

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
        let cells = identity.geometry.cells(limits, 0)?;
        if cells != mask.len() {
            return Err(Fault::new(Code::Layout, 0, "baseline mask has the wrong cell count"));
        }
        Ok(Self { identity, mask })
    }
}

pub fn read_identity(bytes: &[u8], offset: u64) -> Result<(Identity, usize)> {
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
    Ok((Identity { id, geometry }, length))
}

pub fn read_reference(data: &[u8], offset: u64, limits: &Limits) -> Result<Reference> {
    let (identity, length) = read_identity(data, offset)?;
    let cells = identity.geometry.cells(limits, offset + 4)?;
    let mut read = Reader::new(data, offset);
    read.take(IDENTITY_BYTES)?;
    let origin = read.offset();
    let mask = unpack(read.take(length)?, cells, origin)?;
    read.finish()?;
    Ok(Reference { identity, mask })
}

pub fn encode_reference(reference: &Reference, limits: &Limits) -> Result<Vec<u8>> {
    let identity = reference.identity;
    let expected = identity.geometry.cells(limits, 0)?;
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
    write.append(&packed);
    Ok(write.into_vec())
}
