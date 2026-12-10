use crate::baseline::Reference;
use crate::bits::{ Code, Fault };
use crate::index::{ Archive, DirectoryState, DirectoryVersion, Finding, Location };
use crate::mask::Tally;
use crate::parcel::{ Batch, DecodeWork, DecodedGroup };
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

#[derive(Clone, Debug, Default)]
pub struct AuditStats {
    pub archived_bytes: u64,
    pub baseline_records: usize,
    pub implicated_baselines: usize,
    pub batch_records: usize,
    pub group_records: usize,
    pub healthy_groups: usize,
    pub blocked_groups: usize,
    pub rejected_groups: usize,
    pub work_cells: u64,
    pub values: usize,
    pub quality: Tally,
}

#[derive(Clone, Debug)]
pub struct Audit {
    pub directory: DirectoryState,
    pub saved_directory_version: Option<DirectoryVersion>,
    pub scan_halted: bool,
    pub stats: AuditStats,
    pub baseline_uses: BTreeMap<u32, Vec<(u32, u16)>>,
    pub findings: Vec<Finding>,
}

impl Audit {
    pub fn is_healthy(&self) -> bool {
        self.findings.is_empty() && !self.scan_halted
    }

    /// True when all archived data verifies. Directory-level findings, such as
    /// a sampling-grid conflict or a rebuildable directory, are tolerated.
    pub fn data_is_healthy(&self) -> bool {
        !self.scan_halted &&
            self.findings.iter().all(|finding| finding.location.is_directory_level())
    }

    /// Findings caused by a directory grid contradicting a batch body. Each
    /// identifies its group and the directory row that disagrees.
    pub fn grid_conflicts(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|finding| matches!(finding.location, Location::Entry(..)))
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchSummary {
    pub number: u32,
    pub start: i64,
    pub until: i64,
    pub step: u32,
    pub ticks: u32,
    pub offset: u64,
    pub group_count: usize,
}

impl From<&Batch> for BatchSummary {
    fn from(batch: &Batch) -> Self {
        Self {
            number: batch.header.id,
            start: batch.header.grid.start(),
            until: batch.header.grid.end(),
            step: batch.header.grid.step(),
            ticks: batch.header.grid.ticks(),
            offset: batch.frame.offset,
            group_count: batch.groups.len(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupSummary {
    pub number: u16,
    pub baseline: Option<u32>,
    pub span: u64,
    pub encoded_bytes: usize,
    pub quality: Tally,
    pub values: usize,
}

impl GroupSummary {
    pub fn from_group(batch: &Batch, decoded: &DecodedGroup) -> Option<Self> {
        let span = batch.group(decoded.id)?;
        Some(Self {
            number: decoded.id,
            baseline: span.baseline,
            span: batch.frame.body() + (span.relative as u64),
            encoded_bytes: span.byte_count(),
            quality: decoded.tally(),
            values: decoded.values.len(),
        })
    }
}

pub fn audit<R: Read + Seek>(archive: &mut Archive<R>) -> Audit {
    let mut findings = archive.findings().to_vec();
    let baseline_uses = archive.baseline_usage();
    let references = archive.registered().to_vec();
    let limits = archive.limits().clone();
    let mut stats = AuditStats {
        archived_bytes: archive.archived_bytes(),
        baseline_records: references.len(),
        implicated_baselines: baseline_uses.len(),
        ..AuditStats::default()
    };
    let mut budget = DecodeWork::new(limits.work_cells);
    for record in references {
        let geometry = record.identity.geometry;
        if let Ok(cells) = geometry.cells(&limits, record.frame.body()) {
            if let Err(fault) = budget.charge(cells as u64, record.frame.body()) {
                findings.push(Finding::new(Location::Baseline(record.identity.id), fault));
                break;
            }
            stats.work_cells = budget.used();
        }
        let result = record
            .read(archive.input_mut(), &limits)
            .and_then(|reference| { validate_baseline(archive, &reference, record.frame.body()) });
        if let Err(fault) = result {
            findings.push(Finding::new(Location::Baseline(record.identity.id), fault));
        }
    }

    let kept: Vec<_> = archive
        .batches()
        .map(|batch| batch.header.id)
        .collect();
    'batches: for id in kept {
        let batch = archive.batch(id).expect("batch retained in archive").clone();
        stats.batch_records += 1;
        if let Err(fault) = batch.frame.verify(archive.input_mut()) {
            findings.push(Finding::new(Location::Batch(id), fault));
        }
        for span in &batch.groups {
            let width = archive
                .catalog()
                .group(span.group)
                .expect("group has been catalog-checked")
                .sensors.len() as u64;
            let cost = width * u64::from(batch.header.grid.ticks());
            if let Err(fault) = budget.charge(cost, batch.frame.body() + (span.relative as u64)) {
                findings.push(Finding::new(Location::Group(id, span.group, span.baseline), fault));
                break 'batches;
            }
            stats.work_cells = budget.used();
            stats.group_records += 1;
            match archive.decode(id, span.group) {
                Ok(decoded) => {
                    stats.quality.add_batch(&decoded.tally());
                    stats.values += decoded.values.len();
                    stats.healthy_groups += 1;
                }
                Err(fault) => {
                    let is_dependency_fault =
                        span.baseline.is_some() &&
                        (fault.code == Code::Reference ||
                            fault.code == Code::Duplicate ||
                            fault.offset < batch.frame.body());
                    if is_dependency_fault {
                        stats.blocked_groups += 1;
                    } else {
                        stats.rejected_groups += 1;
                    }
                    findings.push(
                        Finding::new(Location::Group(id, span.group, span.baseline), fault)
                    );
                }
            }
        }
    }
    findings.sort_by_key(|finding| (finding.fault.offset, finding.location));
    Audit {
        directory: archive.directory_state().clone(),
        saved_directory_version: archive.saved_directory_version(),
        scan_halted: archive.scan_halted(),
        stats,
        baseline_uses,
        findings,
    }
}

fn validate_baseline<R: Read + Seek>(
    archive: &Archive<R>,
    reference: &Reference,
    offset: u64
) -> crate::bits::Result<()> {
    let geometry = reference.identity.geometry;
    if archive.catalog().group_width(geometry.group, offset)? != geometry.width {
        return Err(
            Fault::new(
                Code::Layout,
                offset,
                "baseline declares a different width than its sensor group"
            )
        );
    }
    Ok(())
}
