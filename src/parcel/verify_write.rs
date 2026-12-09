use super::{ Batch, BatchHeader, Catalog, GroupInput, GroupSpan };
use crate::baseline::{ Geometry, Reference };
use crate::bits::{ checksum, Code, Fault, Limits, Reader, Result };
use crate::mask::decode;
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

/// Decode every group of an already re-parsed batch and prove the round trip
/// preserves the original time grid, qualities and measurements.
///
/// The `batch` argument comes from the production `read_batch` table parser,
/// so the header CRC, row ordering, length ranges and no-trailing-bytes rule
/// have already been exercised. Baselines are served from the writer's
/// in-memory reference book rather than from frames, so this check works on
/// any write target, including a non-seekable stream. Geometry eligibility and
/// the codec/reference agreement are still enforced exactly as the on-disk
/// decode path enforces them.
pub fn verify_batch<R: Read + Seek>(
    input: &mut R,
    batch: &Batch,
    catalog: &Catalog,
    limits: &Limits,
    original_header: &BatchHeader,
    original_groups: &[GroupInput],
    references: &BTreeMap<u32, Reference>
) -> Result<()> {
    let frame = batch.frame;
    verify_grid(batch, original_header)?;
    if batch.groups.len() != original_groups.len() {
        return Err(
            Fault::new(
                Code::Layout,
                frame.body(),
                "readback group count does not match the staged batch"
            )
        );
    }
    for span in &batch.groups {
        let staged = original_groups
            .iter()
            .find(|item| item.group == span.group)
            .ok_or_else(|| {
                Fault::new(
                    Code::Layout,
                    frame.body(),
                    format!("readback produced an unexpected group {}", span.group)
                )
            })?;
        verify_one(input, catalog, references, batch, span, staged, limits)?;
    }
    Ok(())
}

fn verify_grid(batch: &Batch, original: &BatchHeader) -> Result<()> {
    if batch.header.id != original.id {
        return Err(
            Fault::new(Code::Layout, batch.frame.body(), "readback changed the batch number")
        );
    }
    let actual = batch.header.grid;
    let expected = original.grid;
    if
        actual.start() != expected.start() ||
        actual.step() != expected.step() ||
        actual.ticks() != expected.ticks() ||
        actual.end() != expected.end()
    {
        return Err(
            Fault::new(
                Code::Layout,
                batch.frame.body(),
                format!(
                    "readback time grid {}:{}:{} does not match {}:{}:{}",
                    actual.start(),
                    actual.step(),
                    actual.ticks(),
                    expected.start(),
                    expected.step(),
                    expected.ticks()
                )
            )
        );
    }
    Ok(())
}

fn verify_one<R: Read + Seek>(
    input: &mut R,
    catalog: &Catalog,
    references: &BTreeMap<u32, Reference>,
    batch: &Batch,
    span: &GroupSpan,
    staged: &GroupInput,
    limits: &Limits
) -> Result<()> {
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

    let reference = span
        .baseline
        .map(|id| {
            let stored = references
                .get(&id)
                .ok_or_else(||
                    Fault::new(Code::Reference, origin, format!("baseline {id} is absent"))
                )?;
            if stored.identity.geometry != geometry {
                return Err(
                    Fault::new(
                        Code::Reference,
                        origin,
                        format!("baseline {id} geometry does not match group {}", span.group)
                    )
                );
            }
            Ok(stored)
        })
        .transpose()?;

    // The same mask decoder the archive reader uses, including delta XOR
    // resolution against the referenced baseline and canonical run checks.
    let mask = decode(
        span.codec,
        &body[..span.mask_bytes],
        cells,
        reference.map(|entry| &entry.mask),
        origin
    )?;
    if mask.present() != span.values {
        return Err(
            Fault::new(
                Code::Layout,
                origin,
                "readback present count disagrees with the stored value count"
            )
        );
    }
    if mask.states() != staged.mask.states() {
        return Err(
            Fault::new(
                Code::Layout,
                origin,
                format!("group {} mask changed during write and readback", span.group)
            )
        );
    }

    let mut read = Reader::new(&body[span.mask_bytes..], origin + (span.mask_bytes as u64));
    let mut values = Vec::with_capacity(span.values);
    for _ in 0..span.values {
        values.push(read.i32()?);
    }
    read.finish()?;
    if values != staged.values {
        return Err(
            Fault::new(
                Code::Layout,
                origin,
                format!("group {} values changed during write and readback", span.group)
            )
        );
    }
    Ok(())
}
