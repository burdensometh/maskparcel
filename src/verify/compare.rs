use crate::bits::Result;
use crate::index::Archive;
use crate::mask::Quality;
use crate::parcel::DecodeWork;
use std::collections::BTreeSet;
use std::io::{ Read, Seek };

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DifferenceKind {
    Catalog,
    AbsentBatch,
    Grid,
    AbsentGroup,
    Unreadable,
    Cell,
}

impl DifferenceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::AbsentBatch => "absent-batch",
            Self::Grid => "grid",
            Self::AbsentGroup => "absent-group",
            Self::Unreadable => "unreadable",
            Self::Cell => "cell",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Difference {
    pub kind: DifferenceKind,
    pub batch: Option<u32>,
    pub group: Option<u16>,
    pub tick: Option<usize>,
    pub sensor: Option<u16>,
    pub left: String,
    pub right: String,
}

pub struct Reconciliation {
    pub compared_batches: usize,
    pub compared_groups: usize,
    pub compared_cells: usize,
    pub observed_differences: usize,
    pub omitted_differences: usize,
}

struct Collector<F> {
    emit: F,
    remaining: usize,
    state: Reconciliation,
}

impl<F: FnMut(Difference) -> Result<()>> Collector<F> {
    fn push(&mut self, difference: Difference) -> Result<()> {
        self.state.observed_differences += 1;
        if self.remaining == 0 {
            self.state.omitted_differences += 1;
        } else {
            self.remaining -= 1;
            (self.emit)(difference)?;
        }
        Ok(())
    }

    fn layout(
        &mut self,
        kind: DifferenceKind,
        batch: Option<u32>,
        group: Option<u16>,
        left: impl Into<String>,
        right: impl Into<String>
    ) -> Result<()> {
        self.push(Difference {
            kind,
            batch,
            group,
            tick: None,
            sensor: None,
            left: left.into(),
            right: right.into(),
        })
    }
}

pub fn compare<L: Read + Seek, R: Read + Seek>(
    left: &mut Archive<L>,
    right: &mut Archive<R>,
    detail_limit: usize,
    emit: impl FnMut(Difference) -> Result<()>
) -> Result<Reconciliation> {
    let mut collector = Collector {
        emit,
        remaining: detail_limit,
        state: Reconciliation {
            compared_batches: 0,
            compared_groups: 0,
            compared_cells: 0,
            observed_differences: 0,
            omitted_differences: 0,
        },
    };
    let left_faults = blocking_count(left);
    let right_faults = blocking_count(right);
    if left_faults != 0 || right_faults != 0 {
        collector.layout(
            DifferenceKind::Unreadable,
            None,
            None,
            format!("{left_faults} structural findings"),
            format!("{right_faults} structural findings")
        )?;
    }
    if left.catalog() != right.catalog() {
        collector.layout(
            DifferenceKind::Catalog,
            None,
            None,
            catalog_facts(left),
            catalog_facts(right)
        )?;
    }
    let batches: BTreeSet<_> = left
        .batches()
        .chain(right.batches())
        .map(|batch| batch.header.id)
        .collect();
    let mut budget = DecodeWork::new(left.limits().work_cells.min(right.limits().work_cells));
    for number in batches {
        let left_batch = left.batch(number).cloned();
        let right_batch = right.batch(number).cloned();
        let (Some(a), Some(b)) = (&left_batch, &right_batch) else {
            collector.layout(
                DifferenceKind::AbsentBatch,
                Some(number),
                None,
                presence(left_batch.is_some()),
                presence(right_batch.is_some())
            )?;
            continue;
        };
        collector.state.compared_batches += 1;
        if a.header.grid != b.header.grid {
            let describe = |grid: crate::parcel::Grid| {
                format!("{}:{}:{}", grid.start(), grid.step(), grid.ticks())
            };
            collector.layout(
                DifferenceKind::Grid,
                Some(number),
                None,
                describe(a.header.grid),
                describe(b.header.grid)
            )?;
            continue;
        }
        let groups: BTreeSet<_> = a.groups
            .iter()
            .chain(b.groups.iter())
            .map(|group| group.group)
            .collect();
        for group in groups {
            let has_a = a.group(group).is_some();
            let has_b = b.group(group).is_some();
            if !has_a || !has_b {
                collector.layout(
                    DifferenceKind::AbsentGroup,
                    Some(number),
                    Some(group),
                    presence(has_a),
                    presence(has_b)
                )?;
                continue;
            }
            let members_left = &left.catalog().group(group).expect("validated group").sensors;
            let members_right = &right.catalog().group(group).expect("validated group").sensors;
            if members_left != members_right {
                collector.layout(
                    DifferenceKind::Catalog,
                    Some(number),
                    Some(group),
                    format!("{members_left:?}"),
                    format!("{members_right:?}")
                )?;
                continue;
            }
            let cells = (members_left.len() as u64) * u64::from(a.header.grid.ticks());
            budget.charge(cells.saturating_mul(2), a.frame.offset)?;
            let a = left.decode(number, group);
            let b = right.decode(number, group);
            match (a, b) {
                (Ok(a), Ok(b)) => {
                    collector.state.compared_groups += 1;
                    let sensors = &left.catalog().group(group).expect("validated group").sensors;
                    for (first, second) in a.samples(0).zip(b.samples(0)) {
                        collector.state.compared_cells += 1;
                        if first != second {
                            collector.push(Difference {
                                kind: DifferenceKind::Cell,
                                batch: Some(number),
                                group: Some(group),
                                tick: Some(first.0),
                                sensor: Some(sensors[first.1]),
                                left: cell(first.2, first.3),
                                right: cell(second.2, second.3),
                            })?;
                        }
                    }
                }
                (first, second) => {
                    collector.layout(
                        DifferenceKind::Unreadable,
                        Some(number),
                        Some(group),
                        read_status(first),
                        read_status(second)
                    )?;
                }
            }
        }
    }
    Ok(collector.state)
}

fn read_status<T>(decoded: Result<T>) -> String {
    match decoded {
        Ok(_) => "readable".to_owned(),
        Err(fault) => fault.to_string(),
    }
}

fn presence(exists: bool) -> &'static str {
    if exists { "present" } else { "absent" }
}

fn cell(quality: Quality, value: Option<i32>) -> String {
    match value {
        Some(number) => format!("{}:{number}", quality.label()),
        None => quality.label().to_owned(),
    }
}

fn blocking_count<R: Read + Seek>(archive: &Archive<R>) -> usize {
    archive
        .findings()
        .iter()
        .filter(|finding| finding.location != crate::index::Location::Directory)
        .count()
}

fn catalog_facts<R: Read + Seek>(archive: &Archive<R>) -> String {
    format!(
        "{} sensors, {} groups",
        archive.catalog().sensors().len(),
        archive.catalog().groups().len()
    )
}
