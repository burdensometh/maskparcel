use super::audit;
use crate::baseline::Reference;
use crate::bits::{ cap, Code, Fault, Result, Limits };
use crate::index::{ Archive, ParcelWriter };
use crate::parcel::{ consume_extension, FrameSink };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ BufRead, Read, Seek, SeekFrom, Write };

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AppendReport {
    pub retained_bytes: u64,
    pub retained_frames: u32,
    pub appended_batches: usize,
    pub appended_baselines: usize,
    pub directory_entries: usize,
    pub archive_bytes: u64,
}

/// Appends new batches to an existing archive.
///
/// The old content is copied verbatim: the preamble, catalog, baselines and
/// batches keep their bytes and frame numbers, and only the trailing
/// directory frame is dropped and replaced by an extended one. New frames
/// therefore continue the old sequence and the old directory addresses stay
/// valid. The operation first verifies the existing prefix, then reads the
/// new text; any mismatch (unknown baseline, repeated batch number, an
/// interrupted batch) is reported before the caller's staging file is
/// replaced, so the original archive itself is never mutated on failure.
pub fn append<R: Read + Seek, S: BufRead, W: Write>(
    archive: &mut Archive<R>,
    source: S,
    output: &mut W,
    limits: &Limits
) -> Result<AppendReport> {
    let evidence = audit(archive);
    if !evidence.data_is_healthy() {
        return Err(
            Fault::new(
                Code::Index,
                archive.trusted_extent().0,
                "archive can only be appended when every pre-directory frame verifies"
            )
        );
    }
    let (retained_bytes, retained_frames) = archive.trusted_extent();
    let limits = limits.clone();
    cap(retained_frames as usize, limits.frame_count, retained_bytes, "frame count")?;

    // Load every resident baseline in full so the appended text can resolve
    // references declared in an earlier run as well as its own.
    let mut references: BTreeMap<u32, Reference> = BTreeMap::new();
    let registered = archive.registered().to_vec();
    for record in registered {
        let reference = record.read(archive.input_mut(), &limits)?;
        references.insert(reference.identity.id, reference);
    }
    let catalog = archive.catalog().clone();
    let directory = archive.directory().clone();
    let batches: BTreeSet<u32> = archive
        .batches()
        .map(|batch| batch.header.id)
        .collect();
    let batch_before = batches.len();
    let baseline_before = references.len();

    let reader = archive.input_mut();
    reader.seek(SeekFrom::Start(0)).map_err(|error| Fault::io(0, error))?;
    let copied = std::io
        ::copy(&mut reader.take(retained_bytes), output)
        .map_err(|error| Fault::io(0, error))?;
    if copied != retained_bytes {
        return Err(Fault::new(Code::Truncated, copied, "archive changed while copying frames"));
    }

    let sink = FrameSink::resume(&mut *output, retained_bytes, retained_frames, limits.clone())?;
    let mut writer = ParcelWriter::resume(
        sink,
        &limits,
        catalog.clone(),
        directory,
        references,
        batches
    )?;
    consume_extension(source, &limits, &catalog, |event| writer.event(event))?;
    let appended_batches = writer.batch_count() - batch_before;
    let appended_baselines = writer.baseline_count() - baseline_before;
    let directory_entries = writer.directory_entries();
    let (_, footer) = writer.finish()?;
    let archive_bytes = footer.next();
    Ok(AppendReport {
        retained_bytes,
        retained_frames,
        appended_batches,
        appended_baselines,
        directory_entries,
        archive_bytes,
    })
}
