use crate::bits::{ cap, u32_of, Code, Fault, Frame, Limits, Reader, Result, Writer };
use crate::parcel::Batch;

const DIRECTORY_VERSION: u16 = 1;
const ENTRY_BYTES: usize = 36;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum EntryKind {
    Baseline = 1,
    Batch = 2,
    Group = 3,
}

impl EntryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Batch => "batch",
            Self::Group => "group",
        }
    }

    fn parse(value: u8, offset: u64) -> Result<Self> {
        match value {
            1 => Ok(Self::Baseline),
            2 => Ok(Self::Batch),
            3 => Ok(Self::Group),
            _ => Err(Fault::new(Code::Index, offset, "unknown directory entry type")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Entry {
    pub kind: EntryKind,
    pub group: u16,
    pub id: u32,
    pub location: u64,
    pub from: i64,
    pub until: i64,
    pub reference: u32,
}

impl Entry {
    pub fn baseline(id: u32, group: u16, frame: Frame) -> Self {
        Self {
            kind: EntryKind::Baseline,
            group,
            id,
            location: frame.offset,
            from: 0,
            until: 0,
            reference: 0,
        }
    }

    pub fn batch(batch: &Batch) -> Self {
        Self {
            kind: EntryKind::Batch,
            group: 0,
            id: batch.header.id,
            location: batch.frame.offset,
            from: batch.header.grid.start(),
            until: batch.header.grid.end(),
            reference: 0,
        }
    }

    pub fn batch_entries(batch: &Batch) -> impl Iterator<Item = Self> + '_ {
        let base = Self::batch(batch);
        std::iter::once(base).chain(
            batch.groups.iter().map(move |span| Self {
                kind: EntryKind::Group,
                group: span.group,
                location: batch.frame.body() + (span.relative as u64),
                reference: span.baseline.unwrap_or(0),
                ..base
            })
        )
    }

    fn read(read: &mut Reader<'_>) -> Result<Self> {
        let start = read.offset();
        let kind = EntryKind::parse(read.u8()?, start)?;
        read.zeroes(1)?;
        let group = read.u16()?;
        let id = read.u32()?;
        let location = read.u64()?;
        let from = read.i64()?;
        let until = read.i64()?;
        let reference = read.u32()?;
        let consistent = match kind {
            EntryKind::Baseline => group != 0 && from == 0 && until == 0 && reference == 0,
            EntryKind::Batch => group == 0 && valid_span(from, until) && reference == 0,
            EntryKind::Group => group != 0 && valid_span(from, until),
        };
        if id == 0 || !consistent {
            return Err(Fault::new(Code::Index, start, "directory entry fields disagree"));
        }
        Ok(Self { kind, group, id, location, from, until, reference })
    }

    fn write(self, out: &mut Writer) {
        out.u8(self.kind as u8);
        out.u8(0);
        out.u16(self.group);
        out.u32(self.id);
        out.u64(self.location);
        out.i64(self.from);
        out.i64(self.until);
        out.u32(self.reference);
    }
}

/// A batch or group span covers `from..until`. The saturated end of a grid
/// whose final sample is the largest signed time makes `until == i64::MAX`,
/// which then coincides with its final sample instead of lying beyond it.
/// Every other span keeps the strict half-open ordering.
fn valid_span(from: i64, until: i64) -> bool {
    if until == i64::MAX {
        from <= until
    } else {
        from < until
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Directory {
    entries: Vec<Entry>,
}

impl Directory {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn push_entries(
        &mut self,
        entries: impl ExactSizeIterator<Item = Entry>,
        limits: &Limits,
        offset: u64
    ) -> Result<()> {
        cap(
            self.entries.len().saturating_add(entries.len()),
            limits.directory_entries,
            offset,
            "directory entries"
        )?;
        self.entries.extend(entries);
        Ok(())
    }

    pub fn push_batch(&mut self, batch: &Batch, limits: &Limits) -> Result<()> {
        cap(
            self.entries.len().saturating_add(1 + batch.groups.len()),
            limits.directory_entries,
            batch.frame.offset,
            "directory entries"
        )?;
        self.entries.extend(Entry::batch_entries(batch));
        Ok(())
    }

    pub fn load(data: &[u8], offset: u64, limits: &Limits) -> Result<Self> {
        let mut read = Reader::new(data, offset);
        if read.u16()? != DIRECTORY_VERSION {
            return Err(Fault::new(Code::Index, offset, "unsupported directory version"));
        }
        read.zeroes(2)?;
        let records = read.u32()? as usize;
        cap(records, limits.directory_entries, offset + 4, "directory entries")?;
        if records.checked_mul(ENTRY_BYTES) != Some(read.remaining()) {
            return Err(
                Fault::new(Code::Index, offset, "directory length does not fit entry count")
            );
        }
        let mut entries = Vec::with_capacity(records);
        for _ in 0..records {
            entries.push(Entry::read(&mut read)?);
        }
        read.finish()?;
        Ok(Self { entries })
    }

    pub fn save(&self, limits: &Limits) -> Result<Vec<u8>> {
        cap(self.entries.len(), limits.directory_entries, 0, "directory entries")?;
        let length = self.entries.len().saturating_mul(ENTRY_BYTES).saturating_add(8);
        cap(length, limits.frame_bytes, 0, "directory bytes")?;
        let mut out = Writer::new();
        out.u16(DIRECTORY_VERSION);
        out.u16(0);
        out.u32(u32_of(self.entries.len(), 4, "directory entries")?);
        for &entry in &self.entries {
            entry.write(&mut out);
        }
        Ok(out.into_vec())
    }

    pub fn compare(&self, observed: &Self, offset: u64) -> Result<()> {
        if self.entries.len() != observed.entries.len() {
            return Err(
                Fault::new(
                    Code::Index,
                    offset + 4,
                    format!(
                        "directory declares {} records but {} were found",
                        self.entries.len(),
                        observed.entries.len()
                    )
                )
            );
        }
        for (index, (saved, actual)) in self.entries
            .iter()
            .zip(observed.entries.iter())
            .enumerate() {
            if saved != actual {
                return Err(
                    Fault::new(
                        Code::Index,
                        offset + 8 + ((index * ENTRY_BYTES) as u64),
                        format!("directory entry {index} does not match scanned frame")
                    )
                );
            }
        }
        Ok(())
    }
}
