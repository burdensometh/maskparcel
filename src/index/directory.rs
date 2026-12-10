use crate::bits::{ cap, u32_of, Code, Fault, Frame, Limits, Reader, Result, Writer };
use crate::parcel::Batch;

const V1_ENTRY_BYTES: usize = 36;
const V2_ENTRY_BYTES: usize = 48;

/// Wire layout of a directory body. V1 stores only the batch envelope times.
/// V2 additionally stores the discrete sampling grid of every batch and group
/// entry, so a consumer can reconstruct the exact sampled instants without
/// reading the batch body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryVersion {
    V1,
    V2,
}

impl DirectoryVersion {
    pub fn number(self) -> u16 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    pub fn entry_bytes(self) -> usize {
        match self {
            Self::V1 => V1_ENTRY_BYTES,
            Self::V2 => V2_ENTRY_BYTES,
        }
    }

    fn parse(value: u16, offset: u64) -> Result<Self> {
        match value {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            _ => Err(Fault::new(Code::Index, offset, "unsupported directory version")),
        }
    }

    pub fn from_number(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            _ => None,
        }
    }
}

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
    /// Tick spacing of the sampling grid. Zero for baselines and V1 entries.
    pub step: u32,
    /// Number of sampled ticks. Zero for baselines and V1 entries.
    pub ticks: u32,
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
            step: 0,
            ticks: 0,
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
            step: batch.header.grid.step(),
            ticks: batch.header.grid.ticks(),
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

    fn read(read: &mut Reader<'_>, version: DirectoryVersion) -> Result<Self> {
        let start = read.offset();
        let kind = EntryKind::parse(read.u8()?, start)?;
        read.zeroes(1)?;
        let group = read.u16()?;
        let id = read.u32()?;
        let location = read.u64()?;
        let from = read.i64()?;
        let until = read.i64()?;
        let reference = read.u32()?;
        let (step, ticks) = match version {
            DirectoryVersion::V1 => (0, 0),
            DirectoryVersion::V2 => {
                let step = read.u32()?;
                let ticks = read.u32()?;
                read.zeroes(4)?;
                (step, ticks)
            }
        };
        let consistent = match kind {
            EntryKind::Baseline => {
                group != 0 &&
                    from == 0 &&
                    until == 0 &&
                    reference == 0 &&
                    step == 0 &&
                    ticks == 0
            }
            EntryKind::Batch => {
                // A V2 entry must carry a positive sampling grid, but whether
                // that grid agrees with the body is checked separately so a
                // contradicting entry can be reported rather than rejecting
                // the whole directory.
                group == 0 &&
                    from < until &&
                    reference == 0 &&
                    (version == DirectoryVersion::V1 || (step > 0 && ticks > 0))
            }
            EntryKind::Group => {
                group != 0 &&
                    from < until &&
                    (version == DirectoryVersion::V1 || (step > 0 && ticks > 0))
            }
        };
        if id == 0 || !consistent {
            return Err(Fault::new(Code::Index, start, "directory entry fields disagree"));
        }
        Ok(Self {
            kind,
            group,
            id,
            location,
            from,
            until,
            reference,
            step,
            ticks,
        })
    }

    fn write(self, out: &mut Writer, version: DirectoryVersion) {
        out.u8(self.kind as u8);
        out.u8(0);
        out.u16(self.group);
        out.u32(self.id);
        out.u64(self.location);
        out.i64(self.from);
        out.i64(self.until);
        out.u32(self.reference);
        match version {
            DirectoryVersion::V1 => {}
            DirectoryVersion::V2 => {
                out.u32(self.step);
                out.u32(self.ticks);
                out.u32(0);
            }
        }
    }

    /// Fields that locate the physical record. A disagreement here is a
    /// structural directory error, not merely a sampling-grid disagreement.
    fn identity_matches(self, other: Self) -> bool {
        self.kind == other.kind &&
            self.group == other.group &&
            self.id == other.id &&
            self.location == other.location &&
            self.reference == other.reference
    }

    fn grid_matches(self, other: Self) -> bool {
        self.from == other.from &&
            self.until == other.until &&
            self.step == other.step &&
            self.ticks == other.ticks
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridConflict {
    pub index: usize,
    pub batch: u32,
    pub group: u16,
    pub entry_offset: u64,
    pub saved: Entry,
    pub actual: Entry,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Directory {
    version: DirectoryVersion,
    entries: Vec<Entry>,
}

impl Default for Directory {
    fn default() -> Self {
        Self::new(DirectoryVersion::V2)
    }
}

impl Directory {
    pub fn new(version: DirectoryVersion) -> Self {
        Self { version, entries: Vec::new() }
    }

    /// Builds a directory from an ordered list of entries. Intended for callers
    /// that reconstruct a footer from known-good frames.
    pub fn from_entries(version: DirectoryVersion, entries: Vec<Entry>) -> Self {
        Self { version, entries }
    }

    pub fn version(&self) -> DirectoryVersion {
        self.version
    }

    pub fn set_version(&mut self, version: DirectoryVersion) {
        self.version = version;
    }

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
        let version = DirectoryVersion::parse(read.u16()?, offset)?;
        read.zeroes(2)?;
        let records = read.u32()? as usize;
        cap(records, limits.directory_entries, offset + 4, "directory entries")?;
        let entry_bytes = version.entry_bytes();
        if records.checked_mul(entry_bytes) != Some(read.remaining()) {
            return Err(
                Fault::new(Code::Index, offset, "directory length does not fit entry count")
            );
        }
        let mut entries = Vec::with_capacity(records);
        for _ in 0..records {
            entries.push(Entry::read(&mut read, version)?);
        }
        read.finish()?;
        Ok(Self { version, entries })
    }

    pub fn save(&self, limits: &Limits) -> Result<Vec<u8>> {
        self.save_as(self.version, limits)
    }

    pub fn save_as(&self, version: DirectoryVersion, limits: &Limits) -> Result<Vec<u8>> {
        cap(self.entries.len(), limits.directory_entries, 0, "directory entries")?;
        let length = self
            .entries.len()
            .saturating_mul(version.entry_bytes())
            .saturating_add(8);
        cap(length, limits.frame_bytes, 0, "directory bytes")?;
        let mut out = Writer::new();
        out.u16(version.number());
        out.u16(0);
        out.u32(u32_of(self.entries.len(), 4, "directory entries")?);
        for &entry in &self.entries {
            entry.write(&mut out, version);
        }
        Ok(out.into_vec())
    }

    pub fn diff(&self, observed: &Self, offset: u64) -> Result<Vec<GridConflict>> {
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
        let entry_bytes = self.version.entry_bytes();
        let mut conflicts = Vec::new();
        for (index, (saved, actual)) in self.entries
            .iter()
            .zip(observed.entries.iter())
            .enumerate() {
            let at = offset + 8 + ((index * entry_bytes) as u64);
            if !saved.identity_matches(*actual) {
                return Err(
                    Fault::new(
                        Code::Index,
                        at,
                        format!("directory entry {index} does not match scanned frame")
                    )
                );
            }
            match self.version {
                DirectoryVersion::V1 => {
                    // V1 cannot carry a step or tick count; only the envelope
                    // times are available and those must still agree with the
                    // body. A V1 entry is upgraded, not reported as a conflict.
                    if saved.from != actual.from || saved.until != actual.until {
                        return Err(
                            Fault::new(
                                Code::Index,
                                at,
                                format!("directory entry {index} does not match scanned frame")
                            )
                        );
                    }
                }
                DirectoryVersion::V2 => {
                    if !saved.grid_matches(*actual) {
                        let (batch, group) = match saved.kind {
                            EntryKind::Batch => (saved.id, 0),
                            EntryKind::Group => (saved.id, saved.group),
                            EntryKind::Baseline => (saved.id, 0),
                        };
                        conflicts.push(GridConflict {
                            index,
                            batch,
                            group,
                            entry_offset: at,
                            saved: *saved,
                            actual: *actual,
                        });
                    }
                }
            }
        }
        Ok(conflicts)
    }

    pub fn compare(&self, observed: &Self, offset: u64) -> Result<()> {
        match self.diff(observed, offset)? {
            conflicts if conflicts.is_empty() => Ok(()),
            conflicts => {
                let first = &conflicts[0];
                Err(
                    Fault::new(
                        Code::Index,
                        first.entry_offset,
                        format!(
                            "directory entry {} sampling grid disagrees with the batch body",
                            first.index
                        )
                    )
                )
            }
        }
    }
}
