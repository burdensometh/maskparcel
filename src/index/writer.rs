use super::{ Directory, Entry };
use crate::baseline::{ encode_reference, resolve_group, Geometry, Reference };
use crate::bits::{ cap, Code, Fault, FrameKind, Limits, Result };
use crate::parcel::{
    consume,
    encode_batch,
    read_batch,
    verify_batch,
    Catalog,
    FrameSink,
    GroupInput,
    TextEvent,
};
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ BufRead, Cursor, Write };

pub fn import<R: BufRead, W: Write>(source: R, target: W, limits: &Limits) -> Result<W> {
    let mut importer = ParcelWriter::start(target, limits)?;
    consume(source, limits, |event| importer.event(event))?;
    importer.finish()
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
        })
    }

    pub fn finish(mut self) -> Result<W> {
        self.ready()?;
        let footer = self.directory.save(self.limits)?;
        self.sink.append(FrameKind::Directory, &footer)?;
        self.sink.finish()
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
            TextEvent::Catalog(catalog) => {
                self.sink.append(FrameKind::Catalog, &catalog.write()?)?;
                self.catalog = Some(catalog);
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
                // Resolve every `auto` group against the baselines already in
                // this archive. Explicit raw/rle/ref preferences pass through
                // unchanged, preserving the manual reference flow.
                let mut resolved: Vec<GroupInput> = Vec::with_capacity(groups.len());
                for item in groups {
                    let width = catalog.group_width(item.group, 0)?;
                    let preference = resolve_group(
                        item.group,
                        header.grid.ticks(),
                        &item.mask,
                        width,
                        item.preference,
                        &self.references
                    )?;
                    resolved.push(GroupInput {
                        group: item.group,
                        preference,
                        mask: item.mask.clone(),
                        values: item.values.clone(),
                    });
                }
                let bytes = encode_batch(
                    header,
                    &resolved,
                    catalog,
                    self.limits,
                    |id, expected| {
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
                    }
                )?;
                let frame = self.sink.append(FrameKind::Batch, &bytes)?;
                // Decode the table using the same coordinate contract as the
                // archive scanner, then read every payload back under the
                // original time grid and prove the staged data round-trips,
                // including any auto-selected delta reference.
                let mut data = BodyAtOffset { bytes: Cursor::new(bytes), origin: frame.body() };
                let batch = read_batch(&mut data, frame, catalog, self.limits)?;
                verify_batch(
                    &mut data,
                    &batch,
                    catalog,
                    self.limits,
                    &header,
                    &resolved,
                    &self.references
                )?;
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
