use crate::bits::{cap, u32_of, Code, Fault, Limits, Reader, Result, Writer};
use crate::mask::{decode, encode, pack, unpack, Codec, Mask};

pub const IDENTITY_BYTES: usize = 16;
pub const CHAIN_BYTES: usize = IDENTITY_BYTES + 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    pub group: u16,
    pub width: u16,
    pub ticks: u32,
}

impl Geometry {
    pub fn cells(self, limits: &Limits, offset: u64) -> Result<usize> {
        if self.group == 0 || self.width == 0 || self.ticks == 0 {
            return Err(Fault::new(
                Code::Layout,
                offset,
                "baseline group, width and ticks must be positive",
            ));
        }
        cap(self.ticks as usize, limits.ticks, offset, "baseline ticks")?;
        let cells = usize::from(self.width)
            .checked_mul(self.ticks as usize)
            .ok_or_else(|| Fault::new(Code::Bounds, offset, "baseline cell count overflow"))?;
        cap(cells, limits.cells, offset, "baseline cells")?;
        Ok(cells)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub id: u32,
    pub parent: u32,
    pub geometry: Geometry,
}

impl Identity {
    pub fn chained(&self) -> bool {
        self.parent != 0
    }
}

#[derive(Clone, Debug)]
pub struct Reference {
    pub identity: Identity,
    pub mask: Mask,
}

impl Reference {
    pub fn new(identity: Identity, mask: Mask, limits: &Limits) -> Result<Self> {
        if identity.id == 0 {
            return Err(Fault::new(
                Code::Layout,
                0,
                "baseline number must be positive",
            ));
        }
        let cells = identity.geometry.cells(limits, 0)?;
        if cells != mask.len() {
            return Err(Fault::new(
                Code::Layout,
                0,
                "baseline mask has the wrong cell count",
            ));
        }
        Ok(Self { identity, mask })
    }
}

/// A standalone V1 baseline stores its packed quality symbols directly.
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
    let geometry = Geometry {
        group,
        width,
        ticks,
    };
    Ok((
        Identity {
            id,
            parent: 0,
            geometry,
        },
        length,
    ))
}

/// A chained baseline names its parent before the mask length. The stored
/// symbols are the XOR delta against the parent's resolved mask.
pub fn read_chain_identity(bytes: &[u8], offset: u64) -> Result<(Identity, usize)> {
    let mut read = Reader::new(bytes, offset);
    let id = read.u32()?;
    if id == 0 {
        return Err(Fault::new(Code::Layout, offset, "baseline number is zero"));
    }
    let group = read.u16()?;
    let width = read.u16()?;
    let ticks = read.u32()?;
    let parent = read.u32()?;
    if parent == 0 {
        return Err(Fault::new(
            Code::Layout,
            offset + 16,
            "chained baseline parent is zero",
        ));
    }
    let length = read.u32()? as usize;
    let geometry = Geometry {
        group,
        width,
        ticks,
    };
    Ok((
        Identity {
            id,
            parent,
            geometry,
        },
        length,
    ))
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

/// Reads a chained frame body and decodes its delta against the resolved
/// parent mask. The returned reference carries the fully reconstructed,
/// logical mask of this baseline.
pub fn read_chain(data: &[u8], offset: u64, parent: &Mask, limits: &Limits) -> Result<Reference> {
    let (identity, length) = read_chain_identity(data, offset)?;
    let cells = identity.geometry.cells(limits, offset + 4)?;
    let mut read = Reader::new(data, offset);
    read.take(CHAIN_BYTES)?;
    let origin = read.offset();
    let delta = decode(
        Codec::DeltaRuns,
        read.take(length)?,
        cells,
        Some(parent),
        origin,
    )?;
    read.finish()?;
    Ok(Reference {
        identity,
        mask: delta,
    })
}

pub fn encode_reference(reference: &Reference, limits: &Limits) -> Result<Vec<u8>> {
    let identity = reference.identity;
    let expected = identity.geometry.cells(limits, 0)?;
    if identity.id == 0 || identity.parent != 0 || expected != reference.mask.len() {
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

/// Encodes a chained baseline. The delta runs describe the XOR between this
/// baseline's logical mask and its parent's mask.
pub fn encode_chain(reference: &Reference, parent: &Mask, limits: &Limits) -> Result<Vec<u8>> {
    let identity = reference.identity;
    let expected = identity.geometry.cells(limits, 0)?;
    if identity.id == 0 || identity.parent == 0 || expected != reference.mask.len() {
        return Err(Fault::new(
            Code::Layout,
            0,
            "invalid chained baseline reference",
        ));
    }
    let encoded = encode(
        &reference.mask,
        crate::mask::Preference::Baseline(identity.parent),
        Some(parent),
    )?;
    let geometry = identity.geometry;
    let mut write = Writer::new();
    write.u32(identity.id);
    write.u16(geometry.group);
    write.u16(geometry.width);
    write.u32(geometry.ticks);
    write.u32(identity.parent);
    write.u32(u32_of(encoded.bytes.len(), 16, "baseline delta length")?);
    write.append(&encoded.bytes);
    Ok(write.into_vec())
}
