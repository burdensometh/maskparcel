use super::{ Catalog, Grid };
use crate::baseline::{ BaselineBook, BaselineCache, Geometry };
use crate::bits::{
    cap,
    checksum,
    u16_of,
    u32_of,
    Code,
    Fault,
    Frame,
    Limits,
    Reader,
    Result,
    Writer,
};
use crate::mask::{ decode, encode, Codec, Mask, Preference, Quality, Tally };
use std::collections::BTreeSet;
use std::io::{ Read, Seek };

const PREFIX: usize = 24;
const FIXED: usize = PREFIX + 4;
const GROUP_ROW: usize = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchHeader {
    pub id: u32,
    pub grid: Grid,
}

#[derive(Clone, Debug)]
pub struct GroupInput {
    pub group: u16,
    pub preference: Preference,
    pub mask: Mask,
    pub values: Vec<i32>,
}

#[derive(Clone, Debug)]
pub struct GroupSpan {
    pub group: u16,
    pub codec: Codec,
    pub baseline: Option<u32>,
    pub relative: usize,
    pub mask_bytes: usize,
    pub values: usize,
    pub digest: u32,
}

impl GroupSpan {
    pub fn byte_count(&self) -> usize {
        self.mask_bytes + self.values * 4
    }
}

#[derive(Clone, Debug)]
pub struct Batch {
    pub frame: Frame,
    pub header: BatchHeader,
    pub groups: Vec<GroupSpan>,
}

impl Batch {
    pub fn group(&self, id: u16) -> Option<&GroupSpan> {
        let index = self.groups.binary_search_by_key(&id, |span| span.group).ok()?;
        self.groups.get(index)
    }
}

#[derive(Clone, Debug)]
pub struct DecodedGroup {
    pub id: u16,
    pub width: usize,
    pub mask: Mask,
    pub values: Vec<i32>,
}

impl DecodedGroup {
    pub fn tally(&self) -> Tally {
        self.mask.tally()
    }

    pub fn tick_count(&self) -> usize {
        self.mask.len() / self.width
    }

    pub fn samples(
        &self,
        start_tick: usize
    ) -> impl Iterator<Item = (usize, usize, Quality, Option<i32>)> + '_ {
        let start = start_tick.min(self.tick_count()) * self.width;
        let prefix_present = self.mask
            .states()
            [..start].iter()
            .filter(|&&state| state == Quality::Present)
            .count();
        let mut values = self.values[prefix_present..].iter();
        self.mask
            .states()
            [start..].iter()
            .enumerate()
            .map(move |(index, &quality)| {
                let value = if quality == Quality::Present { values.next().copied() } else { None };
                let cell = start + index;
                (cell / self.width, cell % self.width, quality, value)
            })
    }
}

fn read_prefix(prefix: &[u8], origin: u64, limits: &Limits) -> Result<(BatchHeader, usize)> {
    let mut read = Reader::new(prefix, origin);
    let id = read.u32()?;
    if id == 0 {
        return Err(Fault::new(Code::Layout, origin, "batch number is zero"));
    }
    let start = read.i64()?;
    let step = read.u32()?;
    let ticks = read.u32()?;
    let groups = usize::from(read.u16()?);
    read.zeroes(2)?;
    if groups == 0 {
        return Err(Fault::new(Code::Layout, origin + 20, "batch contains no groups"));
    }
    cap(groups, limits.groups, origin + 20, "batch groups")?;
    let grid = Grid::new(start, step, ticks, limits, origin + 4)?;
    Ok((BatchHeader { id, grid }, groups))
}

pub fn read_batch<R: Read + Seek>(
    input: &mut R,
    frame: Frame,
    catalog: &Catalog,
    limits: &Limits
) -> Result<Batch> {
    let mut fixed = [0; FIXED];
    frame.read(input, 0, &mut fixed)?;
    let (header, count) = read_prefix(&fixed[..PREFIX], frame.body(), limits)?;
    let table_bytes = count * GROUP_ROW;
    let mut table = vec![0; table_bytes];
    frame.read(input, FIXED, &mut table)?;
    let mut checked = crate::bits::Checksum::default();
    checked.update(&fixed[..PREFIX]);
    checked.update(&table);
    let mut fixed_tail = Reader::new(&fixed[PREFIX..], frame.body() + (PREFIX as u64));
    if fixed_tail.u32()? != checked.finish() {
        return Err(Fault::new(Code::Checksum, frame.body(), "batch group table checksum mismatch"));
    }

    let mut read = Reader::new(&table, frame.body() + (FIXED as u64));
    let mut relative = FIXED + table_bytes;
    let mut groups = Vec::with_capacity(count);
    let mut previous = 0;
    for _ in 0..count {
        let start = read.offset();
        let group = read.u16()?;
        if group <= previous {
            return Err(Fault::new(Code::Canonical, start, "group numbers must be increasing"));
        }
        let codec = Codec::from_byte(read.u8()?, start + 2)?;
        read.zeroes(1)?;
        let reference = read.u32()?;
        let mask_bytes = read.u32()? as usize;
        let values = read.u32()? as usize;
        let digest = read.u32()?;
        read.zeroes(4)?;
        catalog.group_width(group, start)?;
        let size = values
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(mask_bytes))
            .ok_or_else(|| Fault::new(Code::Bounds, start + 8, "group bytes overflow"))?;
        frame.range(relative, size)?;

        let baseline = if reference == 0 { None } else { Some(reference) };
        groups.push(GroupSpan {
            group,
            codec,
            baseline,
            relative,
            mask_bytes,
            values,
            digest,
        });
        relative += size;
        previous = group;
    }
    if relative != frame.bytes {
        return Err(
            Fault::new(
                Code::Canonical,
                frame.body() + (relative as u64),
                "trailing bytes after batch groups"
            )
        );
    }
    Ok(Batch { frame, header, groups })
}

pub fn decode_group<R: Read + Seek>(
    input: &mut R,
    catalog: &Catalog,
    book: &BaselineBook,
    cache: &mut BaselineCache,
    batch: &Batch,
    span: &GroupSpan,
    limits: &Limits
) -> Result<DecodedGroup> {
    let origin = batch.frame.range(span.relative, span.byte_count())?;
    let width = catalog.group_width(span.group, origin)?;
    let geometry = Geometry {
        group: span.group,
        width,
        ticks: batch.header.grid.ticks(),
    };
    let cells = geometry.cells(limits, origin)?;
    if span.values > cells {
        return Err(Fault::new(Code::Layout, origin, "group value count exceeds cell count"));
    }
    if span.codec.uses_baseline() != span.baseline.is_some() {
        return Err(Fault::new(Code::Reference, origin, "group codec and baseline field disagree"));
    }
    let mut body = vec![0; span.byte_count()];
    batch.frame.read(input, span.relative, &mut body)?;
    if checksum(&body) != span.digest {
        return Err(Fault::new(Code::Checksum, origin, "group payload checksum mismatch"));
    }
    let reference = span.baseline
        .map(|id| {
            cache.reference(input, book, id, geometry, batch.frame, limits)
        })
        .transpose()?;
    let mask = decode(
        span.codec,
        &body[..span.mask_bytes],
        cells,
        reference.as_ref().map(|entry| &entry.mask),
        origin
    )?;
    if mask.present() != span.values {
        return Err(
            Fault::new(
                Code::Layout,
                origin,
                format!(
                    "mask has {} present cells but group stores {} values",
                    mask.present(),
                    span.values
                )
            )
        );
    }
    let mut read = Reader::new(&body[span.mask_bytes..], origin + (span.mask_bytes as u64));
    let mut values = Vec::with_capacity(span.values);
    for _ in 0..span.values {
        values.push(read.i32()?);
    }
    Ok(DecodedGroup { id: span.group, width: usize::from(width), mask, values })
}

pub fn encode_batch<'a>(
    header: BatchHeader,
    input: &[GroupInput],
    catalog: &Catalog,
    limits: &Limits,
    mut reference: impl FnMut(u32, Geometry) -> Result<&'a Mask>
) -> Result<Vec<u8>> {
    cap(input.len(), limits.groups, 0, "batch groups")?;
    if input.is_empty() || header.id == 0 {
        return Err(Fault::new(Code::Layout, 0, "batch needs a number and at least one group"));
    }
    let mut prefix = Writer::new();
    prefix.u32(header.id);
    prefix.i64(header.grid.start());
    prefix.u32(header.grid.step());
    prefix.u32(header.grid.ticks());
    prefix.u16(u16_of(input.len(), 20, "batch groups")?);
    prefix.u16(0);

    let mut table = Writer::new();
    let mut body = Writer::new();
    let mut ordered: Vec<_> = input.iter().collect();
    ordered.sort_by_key(|item| item.group);
    let mut seen = BTreeSet::new();
    for item in ordered {
        if !seen.insert(item.group) {
            return Err(Fault::new(Code::Duplicate, 0, format!("repeated group {}", item.group)));
        }
        let geometry = Geometry {
            group: item.group,
            width: catalog.group_width(item.group, 0)?,
            ticks: header.grid.ticks(),
        };
        if
            geometry.cells(limits, 0)? != item.mask.len() ||
            item.mask.present() != item.values.len()
        {
            return Err(
                Fault::new(
                    Code::Layout,
                    0,
                    format!("group {} mask or values have the wrong length", item.group)
                )
            );
        }
        let (reference_id, base) = match item.preference {
            Preference::Baseline(id) => (id, Some(reference(id, geometry)?)),
            _ => (0, None),
        };
        let encoded = encode(&item.mask, item.preference, base)?;
        let total =
            FIXED +
            input.len() * GROUP_ROW +
            body.len() +
            encoded.bytes.len() +
            item.values.len() * 4;
        cap(total, limits.frame_bytes, 0, "batch frame bytes")?;
        let start = body.len();
        body.append(&encoded.bytes);
        for &value in &item.values {
            body.i32(value);
        }
        table.u16(item.group);
        table.u8(encoded.codec as u8);
        table.u8(0);
        table.u32(reference_id);
        table.u32(u32_of(encoded.bytes.len(), 0, "mask bytes")?);
        table.u32(u32_of(item.values.len(), 0, "group values")?);
        table.u32(checksum(&body.as_slice()[start..]));
        table.u32(0);
    }
    let mut digest = crate::bits::Checksum::default();
    digest.update(prefix.as_slice());
    digest.update(table.as_slice());
    prefix.u32(digest.finish());
    prefix.append(table.as_slice());
    prefix.append(body.as_slice());
    Ok(prefix.into_vec())
}
