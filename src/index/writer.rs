use super::{ Directory, Entry };
use crate::baseline::{ encode_reference, Geometry, Reference };
use crate::bits::{ cap, Code, Fault, Frame, FrameKind, Limits, Result };
use crate::parcel::{ consume, encode_batch, read_batch, Catalog, FrameSink, TextEvent };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ BufRead, Cursor, Write };

pub fn import<R: BufRead, W: Write>(source: R, target: W, limits: &Limits) -> Result<W> {
    let mut importer = ParcelWriter::start(target, limits)?;
    consume(source, limits, |event| importer.event(event))?;
    importer.finish().map(|(output, _)| output)
}

pub struct ParcelWriter<'a, W> {
    sink: FrameSink<W>,
    limits: &'a Limits,
    catalog: Option<Catalog>,
    directory: Directory,
    references: BTreeMap<u32, Reference>,
    reference_cells: usize,
    batches: BTreeSet<u32>,
    unusable: bool,
    resumed: bool,
}

impl<'a, W: Write> ParcelWriter<'a, W> {
    pub fn start(target: W, limits: &'a Limits) -> Result<Self> {
        Ok(Self {
            sink: FrameSink::start(target, limits.clone())?,
            limits,
            catalog: None,
            directory: Directory::default(),
            references: BTreeMap::new(),
            reference_cells: 0,
            batches: BTreeSet::new(),
            unusable: false,
            resumed: false,
        })
    }

    /// Continue a writer from the state recovered from a verified archive
    /// prefix. The sink must already point past the last retained frame, so
    /// newly written frames keep the existing byte content and numbering.
    pub fn resume(
        sink: FrameSink<W>,
        limits: &'a Limits,
        catalog: Catalog,
        directory: Directory,
        references: BTreeMap<u32, Reference>,
        batches: BTreeSet<u32>
    ) -> Result<Self> {
        cap(references.len(), limits.baselines, 0, "baseline count")?;
        cap(batches.len(), limits.batches, 0, "batch count")?;
        let mut reference_cells = 0_usize;
        for reference in references.values() {
            reference_cells = reference_cells
                .checked_add(reference.mask.len())
                .ok_or_else(|| Fault::new(Code::Bounds, 0, "resident reference cells overflow"))?;
        }
        cap(reference_cells, limits.cells.saturating_mul(16), 0, "resident reference cells")?;
        cap(directory.entries().len(), limits.directory_entries, 0, "directory entries")?;
        Ok(Self {
            sink,
            limits,
            catalog: Some(catalog),
            directory,
            references,
            reference_cells,
            batches,
            unusable: false,
            resumed: true,
        })
    }

    pub fn finish(mut self) -> Result<(W, Frame)> {
        self.ready()?;
        let footer = self.directory.save(self.limits)?;
        let frame = self.sink.append(FrameKind::Directory, &footer)?;
        self.sink.finish().map(|output| (output, frame))
    }

    pub fn directory_entries(&self) -> usize {
        self.directory.entries().len()
    }

    pub fn batch_count(&self) -> usize {
        self.batches.len()
    }

    pub fn baseline_count(&self) -> usize {
        self.references.len()
    }

    pub fn event(&mut self, event: TextEvent) -> Result<()> {
        self.ready()?;
        let result = self.write_event(event);
        self.unusable = result.is_err();
        result
    }

    fn ready(&self) -> Result<()> {
        if self.unusable {
            return Err(Fault::new(Code::Layout, 0, "cannot append to a failed archive writer"));
        }
        Ok(())
    }

    fn write_event(&mut self, event: TextEvent) -> Result<()> {
        match event {
            TextEvent::Catalog(catalog) if !self.resumed => {
                self.sink.append(FrameKind::Catalog, &catalog.write()?)?;
                self.catalog = Some(catalog);
            }
            TextEvent::Catalog(catalog) => {
                let expected = self.catalog
                    .as_ref()
                    .expect("resumed writer has a catalog");
                if expected != &catalog {
                    return Err(
                        Fault::new(
                            Code::Duplicate,
                            0,
                            "an appended batch must reuse the archived catalog"
                        )
                    );
                }
            }
            TextEvent::Reference(reference) => self.reference(reference)?,
            TextEvent::Batch(header, groups) => {
                if self.batches.contains(&header.id) {
                    return Err(
                        Fault::new(
                            Code::Duplicate,
                            0,
                            format!("batch {} already exists", header.id)
                        )
                    );
                }
                cap(self.batches.len() + 1, self.limits.batches, 0, "batch count")?;
                let catalog = self.catalog
                    .as_ref()
                    .ok_or_else(||
                        Fault::new(Code::Layout, 0, "catalog must precede all batches")
                    )?;
                let bytes = encode_batch(header, &groups, catalog, self.limits, |id, expected| {
                    let reference = self.references
                        .get(&id)
                        .ok_or_else(||
                            Fault::new(
                                Code::Reference,
                                0,
                                format!("baseline {id} was not declared")
                            )
                        )?;
                    check_geometry(reference, expected)?;
                    Ok(&reference.mask)
                })?;
                let frame = self.sink.append(FrameKind::Batch, &bytes)?;
                // Decode the table using the same coordinate contract as the archive scanner.
                let mut data = BodyAtOffset { bytes: Cursor::new(bytes), origin: frame.body() };
                let batch = read_batch(&mut data, frame, catalog, self.limits)?;
                self.directory.push_batch(&batch, self.limits)?;
                self.batches.insert(header.id);
            }
        }
        Ok(())
    }

    fn reference(&mut self, reference: Reference) -> Result<()> {
        let identity = reference.identity;
        if self.references.contains_key(&identity.id) {
            return Err(
                Fault::new(Code::Duplicate, 0, format!("baseline {} already exists", identity.id))
            );
        }
        cap(self.references.len() + 1, self.limits.baselines, 0, "baseline count")?;
        let resident_cells = self.reference_cells.saturating_add(reference.mask.len());
        cap(resident_cells, self.limits.cells.saturating_mul(16), 0, "resident reference cells")?;
        let bytes = encode_reference(&reference, self.limits)?;
        let frame = self.sink.append(FrameKind::Baseline, &bytes)?;
        self.directory.push_entries(
            std::iter::once(Entry::baseline(identity.id, identity.geometry.group, frame)),
            self.limits,
            frame.offset
        )?;
        self.references.insert(identity.id, reference);
        self.reference_cells = resident_cells;
        Ok(())
    }
}

fn check_geometry(reference: &Reference, expected: Geometry) -> Result<()> {
    if reference.identity.geometry != expected {
        return Err(
            Fault::new(
                Code::Reference,
                0,
                format!(
                    "baseline {} has a different group, width or tick count",
                    reference.identity.id
                )
            )
        );
    }
    Ok(())
}

struct BodyAtOffset {
    bytes: Cursor<Vec<u8>>,
    origin: u64,
}

impl std::io::Read for BodyAtOffset {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        std::io::Read::read(&mut self.bytes, output)
    }
}

impl std::io::Seek for BodyAtOffset {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        use std::io::{ Error, ErrorKind, SeekFrom };
        let local = match position {
            SeekFrom::Start(absolute) =>
                SeekFrom::Start(
                    absolute
                        .checked_sub(self.origin)
                        .ok_or_else(||
                            Error::new(ErrorKind::InvalidInput, "position before frame body")
                        )?
                ),
            other => other,
        };
        let address = std::io::Seek::seek(&mut self.bytes, local)?;
        Ok(address + self.origin)
    }
}
