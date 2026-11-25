use crate::bits::{ Code, Fault, Result, FRAME_HEADER, PREAMBLE_SIZE };
use crate::index::Archive;
use crate::mask::Codec;
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CodecUsage {
    pub groups: usize,
    pub cells: u64,
    pub encoded_mask_bytes: u64,
    pub packed_equivalent_bytes: u64,
    pub value_bytes: u64,
}

impl CodecUsage {
    fn add(&mut self, cells: u64, encoded_mask_bytes: u64, value_bytes: u64) {
        self.groups += 1;
        self.cells += cells;
        self.encoded_mask_bytes += encoded_mask_bytes;
        self.packed_equivalent_bytes += cells.div_ceil(4);
        self.value_bytes += value_bytes;
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GroupUsage {
    pub group: u16,
    pub sensors: usize,
    pub independent: CodecUsage,
    pub referenced: CodecUsage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Footprint {
    pub archive_bytes: u64,
    pub preamble_bytes: u64,
    pub envelope_bytes: u64,
    pub catalog_bytes: u64,
    pub baseline_bytes: u64,
    pub group_table_bytes: u64,
    pub directory_bytes: u64,
    pub unexplained_bytes: u64,
    pub packed: CodecUsage,
    pub runs: CodecUsage,
    pub delta: CodecUsage,
    pub groups: Vec<GroupUsage>,
}

impl Footprint {
    pub fn mask_bytes(&self) -> u64 {
        self.packed.encoded_mask_bytes +
            self.runs.encoded_mask_bytes +
            self.delta.encoded_mask_bytes
    }

    pub fn value_bytes(&self) -> u64 {
        self.packed.value_bytes + self.runs.value_bytes + self.delta.value_bytes
    }

    pub fn expected_total(&self) -> u64 {
        self.preamble_bytes +
            self.envelope_bytes +
            self.catalog_bytes +
            self.baseline_bytes +
            self.group_table_bytes +
            self.directory_bytes +
            self.mask_bytes() +
            self.value_bytes() +
            self.unexplained_bytes
    }

    pub fn has_unexplained_bytes(&self) -> bool {
        self.unexplained_bytes != 0
    }
}

/// Uses verified frame boundaries and group lengths. It does not read the
/// value buffers, so integrity checks remain the work of the audit path.
pub fn footprint<R: Read + Seek>(archive: &Archive<R>) -> Result<Footprint> {
    let catalog = archive.catalog_frame();
    let footer = archive.directory_frame();
    let mut result = Footprint {
        archive_bytes: archive.archived_bytes(),
        preamble_bytes: PREAMBLE_SIZE,
        envelope_bytes: FRAME_HEADER,
        catalog_bytes: catalog.bytes as u64,
        baseline_bytes: 0,
        group_table_bytes: 0,
        directory_bytes: 0,
        unexplained_bytes: 0,
        packed: CodecUsage::default(),
        runs: CodecUsage::default(),
        delta: CodecUsage::default(),
        groups: Vec::new(),
    };
    if let Some(frame) = footer {
        result.envelope_bytes += FRAME_HEADER;
        result.directory_bytes += frame.bytes as u64;
    }
    for registered in archive.registered() {
        result.envelope_bytes += FRAME_HEADER;
        result.baseline_bytes += registered.frame.bytes as u64;
    }
    let mut totals = BTreeMap::new();
    for batch in archive.batches() {
        result.envelope_bytes += FRAME_HEADER;
        let mut group_payloads = 0_u64;
        for span in &batch.groups {
            let width = usize::from(archive.catalog().group_width(span.group, batch.frame.offset)?);
            let mask = span.mask_bytes as u64;
            let values = (span.values as u64) * 4;
            let cells = (width as u64) * u64::from(batch.header.grid.ticks());
            let overall = match span.codec {
                Codec::Packed => &mut result.packed,
                Codec::Runs => &mut result.runs,
                Codec::DeltaRuns => &mut result.delta,
            };
            overall.add(cells, mask, values);
            let bucket = totals.entry(span.group).or_insert_with(|| GroupUsage {
                group: span.group,
                sensors: width,
                ..GroupUsage::default()
            });
            if span.codec.uses_baseline() {
                bucket.referenced.add(cells, mask, values);
            } else {
                bucket.independent.add(cells, mask, values);
            }
            group_payloads += mask + values;
        }
        let metadata = (batch.frame.bytes as u64)
            .checked_sub(group_payloads)
            .ok_or_else(|| {
                Fault::new(
                    Code::Bounds,
                    batch.frame.offset,
                    "group bytes exceed their batch envelope"
                )
            })?;
        result.group_table_bytes += metadata;
    }
    result.groups = totals.into_values().collect();
    result.unexplained_bytes = result.archive_bytes
        .checked_sub(result.expected_total())
        .ok_or_else(|| Fault::new(Code::Bounds, 0, "accounted spans exceed archive size"))?;
    Ok(result)
}
