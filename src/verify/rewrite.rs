use super::audit;
use crate::bits::{ cap, write_frame, Code, Fault, FrameKind, Result };
use crate::index::{ Archive, EntryKind };
use crate::mask::{ Codec, Preference };
use crate::parcel::{ write_text, GroupInput, TextEvent };
use std::io::{ self, Read, Seek, SeekFrom, Write };

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReindexReport {
    pub retained_bytes: u64,
    pub retained_frames: u32,
    pub directory_entries: usize,
    pub archive_bytes: u64,
}

pub fn reindex<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    output: &mut W
) -> Result<ReindexReport> {
    let evidence = audit(archive);
    if !evidence.data_is_healthy() {
        return Err(
            Fault::new(
                Code::Index,
                archive.trusted_extent().0,
                "directory can only be replaced when all pre-directory data verifies"
            )
        );
    }
    let (retained_bytes, retained_frames) = archive.trusted_extent();
    let bytes = archive.directory().save(archive.limits())?;
    let sequence = retained_frames
        .checked_add(1)
        .ok_or_else(|| Fault::new(Code::Limit, retained_bytes, "directory sequence overflow"))?;
    let limits = archive.limits().clone();
    cap(sequence as usize, limits.frame_count, retained_bytes, "frame count")?;

    let reader = archive.input_mut();
    reader.seek(SeekFrom::Start(0)).map_err(|error| Fault::io(0, error))?;
    let copied = io
        ::copy(&mut reader.take(retained_bytes), output)
        .map_err(|error| Fault::io(0, error))?;
    if copied != retained_bytes {
        return Err(Fault::new(Code::Truncated, copied, "archive changed while copying frames"));
    }
    let frame = write_frame(
        output,
        retained_bytes,
        FrameKind::Directory,
        sequence,
        &bytes,
        &limits
    )?;
    output.flush().map_err(|error| Fault::io(frame.next(), error))?;
    Ok(ReindexReport {
        retained_bytes,
        retained_frames,
        directory_entries: archive.directory().entries().len(),
        archive_bytes: frame.next(),
    })
}

pub fn unpack<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    output: &mut W,
    keep_references: bool
) -> Result<()> {
    let evidence = audit(archive);
    if let Some(finding) = evidence.findings.first() {
        return Err(finding.fault.clone());
    }
    write_text(output, &TextEvent::Catalog(archive.catalog().clone()))?;
    let clock_order: Vec<_> = archive
        .directory()
        .entries()
        .iter()
        .filter(|entry| entry.kind != EntryKind::Group)
        .copied()
        .collect();
    let registered: std::collections::BTreeMap<_, _> = archive
        .registered()
        .iter()
        .map(|record| (record.identity.id, *record))
        .collect();
    let limits = archive.limits().clone();
    for entry in clock_order {
        match entry.kind {
            EntryKind::Baseline => {
                if keep_references {
                    let record = registered
                        .get(&entry.id)
                        .ok_or_else(|| {
                            Fault::new(
                                Code::Reference,
                                entry.location,
                                "missing baseline record during unpack"
                            )
                        })?;
                    let reference = record.read(archive.input_mut(), &limits)?;
                    write_text(output, &TextEvent::Reference(reference))?;
                }
            }
            EntryKind::Batch => {
                let batch = archive
                    .batch(entry.id)
                    .cloned()
                    .ok_or_else(|| {
                        Fault::new(
                            Code::Layout,
                            entry.location,
                            "missing batch record during unpack"
                        )
                    })?;
                let mut groups = Vec::with_capacity(batch.groups.len());
                for span in &batch.groups {
                    let decoded = archive.decode(entry.id, span.group)?;
                    let preference = match (span.codec, span.baseline, keep_references) {
                        (Codec::Packed, _, _) => Preference::Packed,
                        (Codec::Runs, _, _) => Preference::Runs,
                        (Codec::DeltaRuns, Some(id), true) => Preference::Baseline(id),
                        _ => Preference::Auto,
                    };
                    groups.push(GroupInput {
                        group: span.group,
                        preference,
                        mask: decoded.mask,
                        values: decoded.values,
                    });
                }
                write_text(output, &TextEvent::Batch(batch.header, groups))?;
            }
            EntryKind::Group => {}
        }
    }
    output.flush().map_err(|error| Fault::io(0, error))?;
    Ok(())
}
