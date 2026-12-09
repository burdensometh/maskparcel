use crate::bits::Result;
use crate::index::Archive;
use crate::mask::Quality;
use crate::parcel::{ Catalog, DecodedGroup, DecodeWork };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ Read, Seek };

/// Random-access view of a decoded group's cells, indexed by
/// `tick * width + slot` in the archive's declared slot order.
struct CellGrid {
    cells: Vec<(Quality, Option<i32>)>,
}

impl CellGrid {
    fn from_decoded(decoded: &DecodedGroup) -> Self {
        let mut cells = vec![(Quality::Present, None); decoded.mask.len()];
        for (tick, slot, quality, value) in decoded.samples(0) {
            cells[tick * decoded.width + slot] = (quality, value);
        }
        Self { cells }
    }

    fn at(&self, tick: usize, slot: usize, width: usize) -> (Quality, Option<i32>) {
        self.cells[tick * width + slot]
    }
}

/// Logical catalog equality: sensor numbers/names and group membership as
/// sets.  Slot order is a rewiring layout choice and does not by itself make
/// two catalogs different for a by-number comparison.
fn catalogs_match(left: &Catalog, right: &Catalog) -> bool {
    if left.sensors().len() != right.sensors().len() ||
        left.groups().len() != right.groups().len()
    {
        return false;
    }
    for (sensor_l, sensor_r) in left.sensors().zip(right.sensors()) {
        if sensor_l.id != sensor_r.id || sensor_l.name != sensor_r.name {
            return false;
        }
    }
    for (group_l, group_r) in left.groups().zip(right.groups()) {
        if group_l.id != group_r.id {
            return false;
        }
        let members_l: BTreeSet<u16> = group_l.sensors.iter().copied().collect();
        let members_r: BTreeSet<u16> = group_r.sensors.iter().copied().collect();
        if members_l != members_r {
            return false;
        }
    }
    true
}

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
    if !catalogs_match(left.catalog(), right.catalog()) {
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
        let (Some(batch_l), Some(batch_r)) = (&left_batch, &right_batch) else {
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
        if batch_l.header.grid != batch_r.header.grid {
            let describe = |grid: crate::parcel::Grid| {
                format!("{}:{}:{}", grid.start(), grid.step(), grid.ticks())
            };
            collector.layout(
                DifferenceKind::Grid,
                Some(number),
                None,
                describe(batch_l.header.grid),
                describe(batch_r.header.grid)
            )?;
            continue;
        }
        let groups: BTreeSet<_> = batch_l.groups
            .iter()
            .chain(batch_r.groups.iter())
            .map(|group| group.group)
            .collect();
        for group in groups {
            let has_a = batch_l.group(group).is_some();
            let has_b = batch_r.group(group).is_some();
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
            let members_left: Vec<u16> =
                left.catalog().group(group).expect("validated group").sensors.clone();
            let members_right: Vec<u16> =
                right.catalog().group(group).expect("validated group").sensors.clone();
            let set_left: BTreeSet<u16> = members_left.iter().copied().collect();
            let set_right: BTreeSet<u16> = members_right.iter().copied().collect();
            if set_left != set_right {
                // A real membership change: report the ordered declarations so
                // the reader sees which sensors belong to the group.
                collector.layout(
                    DifferenceKind::Catalog,
                    Some(number),
                    Some(group),
                    format!("{members_left:?}"),
                    format!("{members_right:?}")
                )?;
                continue;
            }
            // Same sensor set, possibly in a different slot order after
            // rewiring.  Compare every sample by sensor number and tick so a
            // slot permutation is never read as a measurement change.
            let width = members_left.len();
            let cells = (width as u64) * u64::from(batch_l.header.grid.ticks());
            budget.charge(cells.saturating_mul(2), batch_l.frame.offset)?;
            let decoded_left = left.decode(number, group);
            let decoded_right = right.decode(number, group);
            match (decoded_left, decoded_right) {
                (Ok(decoded_l), Ok(decoded_r)) => {
                    collector.state.compared_groups += 1;
                    let grid_l = CellGrid::from_decoded(&decoded_l);
                    let grid_r = CellGrid::from_decoded(&decoded_r);
                    let slot_right: BTreeMap<u16, usize> =
                        members_right.iter().enumerate().map(|(slot, &sensor)| (sensor, slot)).collect();
                    let ticks = decoded_l.tick_count();
                    for tick in 0..ticks {
                        for (slot_left, &sensor) in members_left.iter().enumerate() {
                            collector.state.compared_cells += 1;
                            let slot_right_slot = slot_right[&sensor];
                            let (quality_l, value_l) = grid_l.at(tick, slot_left, decoded_l.width);
                            let (quality_r, value_r) = grid_r.at(tick, slot_right_slot, decoded_r.width);
                            if (quality_l, value_l) != (quality_r, value_r) {
                                collector.push(Difference {
                                    kind: DifferenceKind::Cell,
                                    batch: Some(number),
                                    group: Some(group),
                                    tick: Some(tick),
                                    sensor: Some(sensor),
                                    left: cell(quality_l, value_l),
                                    right: cell(quality_r, value_r),
                                })?;
                            }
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
