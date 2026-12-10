use super::{ Directory, DirectoryVersion, Entry, EntryKind, GridConflict };
use super::intervals::Intervals;
use crate::baseline::{ BaselineBook, Registered };
use crate::bits::{ cap, read_start, Code, Fault, Frame, FrameIter, FrameKind, Limits, Result };
use crate::parcel::{ decode_group, read_batch, Batch, Catalog, DecodedGroup, GroupSpan };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ Read, Seek };

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Location {
    Archive,
    Directory,
    /// A directory entry whose sampling grid contradicts the batch body.
    /// Carries the batch, group, the entry's zero-based index and the byte
    /// offset at which its directory row begins.
    Entry(u32, u16, usize, u64),
    Frame(u32),
    Baseline(u32),
    Batch(u32),
    Group(u32, u16, Option<u32>),
}

impl Location {
    /// Findings that concern the directory itself rather than the archived
    /// data. They locate a directory row and never block delivery of verified
    /// batch bodies.
    pub fn is_directory_level(self) -> bool {
        matches!(self, Self::Directory | Self::Entry(..))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finding {
    pub location: Location,
    pub fault: Fault,
}

impl Finding {
    pub fn new(location: Location, fault: Fault) -> Self {
        Self { location, fault }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectoryState {
    /// The saved directory is a self-consistent V2 directory that agrees with
    /// the verified batch bodies, including each group's sampling grid.
    Verified,
    /// The archive carries no directory frame.
    Missing,
    /// The saved directory is valid and structurally agrees with the frames,
    /// but one or more of its sampling grids disagree with the batch body.
    /// The conflicts are reported and the body's grid is authoritative.
    Conflicts(Vec<GridConflict>),
    /// The directory frame or its entries are invalid and must be rebuilt.
    Rebuilt(Fault),
}

impl DirectoryState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Missing => "missing",
            Self::Conflicts(_) => "conflicts",
            Self::Rebuilt(_) => "rebuilt",
        }
    }

    /// The sampling-grid conflicts, if the saved directory has any and is
    /// otherwise structurally sound.
    pub fn conflicts(&self) -> Option<&[GridConflict]> {
        match self {
            Self::Conflicts(conflicts) => Some(conflicts),
            _ => None,
        }
    }
}

pub struct Archive<R> {
    input: R,
    limits: Limits,
    catalog: Catalog,
    catalog_frame: Frame,
    footer_frame: Option<Frame>,
    directory: Directory,
    /// Version of the physically stored directory frame, read from its body
    /// header whenever at least that much of the frame is trustworthy.
    saved_directory_version: Option<DirectoryVersion>,
    directory_state: DirectoryState,
    findings: Vec<Finding>,
    scan_halted: bool,
    baselines: BaselineBook,
    registered: Vec<Registered>,
    batches: BTreeMap<u32, Batch>,
    ordered: Vec<u32>,
    pub(crate) intervals: Intervals,
    archived_bytes: u64,
    content_end: u64,
    content_frames: u32,
}

impl<R: Read + Seek> Archive<R> {
    pub fn open(mut input: R, limits: Limits) -> Result<Self> {
        let length = read_start(&mut input, &limits)?;
        let mut frames = FrameIter::new(length);
        let first = frames
            .next(&mut input, &limits)?
            .ok_or_else(|| Fault::new(Code::Layout, length, "catalog frame is missing"))?;
        if first.kind != FrameKind::Catalog {
            return Err(Fault::new(Code::Layout, first.offset, "catalog must be the first frame"));
        }
        let catalog = Catalog::read(&first.read_verified(&mut input)?, first.body(), &limits)?;
        let mut archive = Self {
            input,
            limits,
            catalog,
            catalog_frame: first,
            footer_frame: None,
            directory: Directory::default(),
            saved_directory_version: None,
            directory_state: DirectoryState::Missing,
            findings: Vec::new(),
            scan_halted: false,
            baselines: BaselineBook::default(),
            registered: Vec::new(),
            batches: BTreeMap::new(),
            ordered: Vec::new(),
            intervals: Intervals::default(),
            archived_bytes: length,
            content_end: first.next(),
            content_frames: first.sequence,
        };
        archive.scan(frames)?;
        archive.ordered = archive.batches.keys().copied().collect();
        archive.ordered.sort_by_key(|number| {
            let batch = &archive.batches[number];
            (batch.header.grid.start(), *number)
        });
        archive.intervals = Intervals::build(archive.ordered.iter().map(|id| &archive.batches[id]));
        Ok(archive)
    }

    fn scan(&mut self, mut frames: FrameIter) -> Result<()> {
        let mut footer = None;
        let mut duplicate_ids = BTreeSet::new();
        let mut batches = 0_usize;
        let mut baseline_frames = 0_usize;
        loop {
            let frame = match frames.next(&mut self.input, &self.limits) {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    break;
                }
                Err(fault) => {
                    self.findings.push(Finding::new(Location::Archive, fault));
                    self.scan_halted = true;
                    break;
                }
            };
            if footer.is_some() {
                self.findings.push(
                    Finding::new(
                        Location::Archive,
                        Fault::new(Code::Layout, frame.offset, "frame appears after directory")
                    )
                );
                self.scan_halted = true;
                break;
            }
            if frame.kind != FrameKind::Directory {
                self.content_end = frame.next();
                self.content_frames = frame.sequence;
            }
            match frame.kind {
                FrameKind::Catalog => {
                    self.findings.push(
                        Finding::new(
                            Location::Frame(frame.sequence),
                            Fault::new(Code::Layout, frame.offset, "duplicate catalog frame")
                        )
                    );
                }
                FrameKind::Baseline => {
                    baseline_frames += 1;
                    cap(baseline_frames, self.limits.baselines, frame.offset, "baseline frames")?;
                    self.add_baseline(frame)?;
                }
                FrameKind::Batch => {
                    batches += 1;
                    cap(batches, self.limits.batches, frame.offset, "batch frames")?;
                    self.add_batch(frame, &mut duplicate_ids)?;
                }
                FrameKind::Directory => {
                    footer = Some(frame);
                }
            }
        }
        self.footer_frame = footer;
        self.check_directory(footer);
        Ok(())
    }

    fn add_baseline(&mut self, frame: Frame) -> Result<()> {
        match self.baselines.add(&mut self.input, frame, &self.limits) {
            Ok(record) => {
                self.registered.push(record);
                self.directory.push_entries(
                    std::iter::once(
                        Entry::baseline(record.identity.id, record.identity.geometry.group, frame)
                    ),
                    &self.limits,
                    frame.offset
                )?;
            }
            Err(fault) if fault.code == Code::Limit => {
                return Err(fault);
            }
            Err(fault) => self.findings.push(Finding::new(Location::Frame(frame.sequence), fault)),
        }
        Ok(())
    }

    fn add_batch(&mut self, frame: Frame, duplicate_ids: &mut BTreeSet<u32>) -> Result<()> {
        let batch = match read_batch(&mut self.input, frame, &self.catalog, &self.limits) {
            Ok(batch) => batch,
            Err(fault) => {
                self.findings.push(Finding::new(Location::Frame(frame.sequence), fault));
                return Ok(());
            }
        };
        self.directory.push_batch(&batch, &self.limits)?;
        let number = batch.header.id;
        if duplicate_ids.contains(&number) || self.batches.remove(&number).is_some() {
            duplicate_ids.insert(number);
            self.findings.push(
                Finding::new(
                    Location::Batch(number),
                    Fault::new(Code::Duplicate, frame.body(), "batch number is repeated")
                )
            );
        } else {
            self.batches.insert(number, batch);
        }
        Ok(())
    }

    fn check_directory(&mut self, frame: Option<Frame>) {
        let Some(frame) = frame else {
            self.findings.push(
                Finding::new(
                    Location::Directory,
                    Fault::new(Code::Index, self.content_end, "directory frame is missing")
                )
            );
            return;
        };
        let result = frame
            .read_verified(&mut self.input)
            .and_then(|data| Directory::load(&data, frame.body(), &self.limits))
            .and_then(|saved| {
                let conflicts = saved.diff(&self.directory, frame.body())?;
                Ok((saved, conflicts))
            });
        self.directory_state = match result {
            Ok((saved, conflicts)) if conflicts.is_empty() => {
                self.saved_directory_version = Some(saved.version());
                DirectoryState::Verified
            }
            Ok((saved, conflicts)) => {
                // The directory is well formed and locates every record, but
                // some of its sampling grids contradict the batch bodies.
                // Report each conflict at its directory position. Query
                // delivery keeps using the body's grid: the observed entries
                // rebuilt from verified frames remain the authority.
                self.saved_directory_version = Some(saved.version());
                let entries: Vec<_> = conflicts
                    .iter()
                    .map(|conflict| {
                        let subject = match conflict.saved.kind {
                            EntryKind::Batch =>
                                format!("batch {}", conflict.batch),
                            EntryKind::Group =>
                                format!("batch {} group {}", conflict.batch, conflict.group),
                            EntryKind::Baseline =>
                                format!("baseline {}", conflict.batch),
                        };
                        Finding::new(
                            Location::Entry(
                                conflict.batch,
                                conflict.group,
                                conflict.index,
                                conflict.entry_offset
                            ),
                            Fault::new(
                                Code::Index,
                                conflict.entry_offset,
                                format!("directory grid for {subject} contradicts the body")
                            )
                        )
                    })
                    .collect();
                self.findings.extend(entries);
                DirectoryState::Conflicts(conflicts)
            }
            Err(fault) => {
                if let Some(version) = probe_directory_version(&mut self.input, frame) {
                    self.saved_directory_version = Some(version);
                }
                self.findings.push(Finding::new(Location::Directory, fault.clone()));
                DirectoryState::Rebuilt(fault)
            }
        };
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn catalog_frame(&self) -> Frame {
        self.catalog_frame
    }

    pub fn directory_frame(&self) -> Option<Frame> {
        self.footer_frame
    }

    pub fn directory(&self) -> &Directory {
        &self.directory
    }

    pub fn directory_state(&self) -> &DirectoryState {
        &self.directory_state
    }

    /// Version of the directory physically stored in the archive, when its
    /// frame could be parsed. A missing or untrusted directory reports `None`.
    pub fn saved_directory_version(&self) -> Option<DirectoryVersion> {
        self.saved_directory_version
    }

    pub fn directory_conflicts(&self) -> &[GridConflict] {
        self.directory_state.conflicts().unwrap_or_default()
    }

    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    pub fn registered(&self) -> &[Registered] {
        &self.registered
    }

    pub fn batches(&self) -> impl Iterator<Item = &Batch> {
        self.ordered.iter().map(move |id| &self.batches[id])
    }

    pub fn batch(&self, id: u32) -> Option<&Batch> {
        self.batches.get(&id)
    }

    pub fn archived_bytes(&self) -> u64 {
        self.archived_bytes
    }

    pub fn trusted_extent(&self) -> (u64, u32) {
        (self.content_end, self.content_frames)
    }

    pub fn scan_halted(&self) -> bool {
        self.scan_halted
    }

    pub fn input_mut(&mut self) -> &mut R {
        &mut self.input
    }

    pub(crate) fn decode_detached(
        &mut self,
        batch: &Batch,
        span: &GroupSpan
    ) -> Result<DecodedGroup> {
        decode_group(&mut self.input, &self.catalog, &self.baselines, batch, span, &self.limits)
    }

    pub fn decode(&mut self, id: u32, group: u16) -> Result<DecodedGroup> {
        let batch = self.batches
            .get(&id)
            .ok_or_else(|| {
                Fault::new(Code::Layout, 0, format!("unknown or ambiguous batch {id}"))
            })?;
        let span = batch
            .group(group)
            .ok_or_else(|| {
                Fault::new(
                    Code::Layout,
                    batch.frame.body(),
                    format!("batch {id} has no group {group}")
                )
            })?;
        decode_group(&mut self.input, &self.catalog, &self.baselines, batch, span, &self.limits)
    }

    pub fn baseline_usage(&self) -> BTreeMap<u32, Vec<(u32, u16)>> {
        let mut uses: BTreeMap<u32, Vec<(u32, u16)>> = BTreeMap::new();
        for batch in self.batches() {
            for group in &batch.groups {
                if let Some(baseline) = group.baseline {
                    uses.entry(baseline).or_default().push((batch.header.id, group.group));
                }
            }
        }
        uses
    }
}

fn probe_directory_version<R: Read + Seek>(
    input: &mut R,
    frame: Frame
) -> Option<DirectoryVersion> {
    let mut header = [0; 2];
    frame.read(input, 0, &mut header).ok()?;
    DirectoryVersion::from_number(u16::from_le_bytes(header))
}
