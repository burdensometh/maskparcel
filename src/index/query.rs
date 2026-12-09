use super::{ Archive, Finding, Location, PlanningWork };
use super::intervals::has_selection;
use crate::bits::{ cap, Code, Fault, Result };
use crate::mask::{ Quality, Tally };
use crate::parcel::{ Batch, Catalog, DecodeWork, Window };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ Read, Seek };
use std::ops::Range;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Selection {
    All,
    Sensors(Vec<u16>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Projection {
    slots: BTreeMap<u16, BTreeSet<usize>>,
}

impl Projection {
    pub fn new(selection: &Selection, catalog: &Catalog) -> Result<Self> {
        let mut slots = BTreeMap::<u16, BTreeSet<usize>>::new();
        match selection {
            Selection::All => {
                for group in catalog.groups() {
                    slots.insert(group.id, (0..group.sensors.len()).collect());
                }
            }
            Selection::Sensors(numbers) => {
                if numbers.is_empty() {
                    return Err(Fault::new(Code::Input, 0, "sensor projection cannot be empty"));
                }
                for &sensor in numbers {
                    let (group, slot) = catalog
                        .lookup(sensor)
                        .ok_or_else(|| {
                            Fault::new(Code::Input, 0, format!("unknown sensor {sensor}"))
                        })?;
                    slots.entry(group).or_default().insert(slot);
                }
            }
        }
        Ok(Self { slots })
    }

    pub fn contains(&self, group: u16, slot: usize) -> bool {
        self.slots.get(&group).is_some_and(|slots| slots.contains(&slot))
    }

    pub fn width(&self, group: u16) -> usize {
        self.slots.get(&group).map_or(0, BTreeSet::len)
    }

    pub fn groups(&self) -> impl Iterator<Item = u16> + '_ {
        self.slots.keys().copied()
    }
}

#[derive(Clone, Debug)]
pub struct QueryOptions {
    pub window: Window,
    pub sensors: Selection,
    pub only_present: bool,
    pub row_limit: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Row {
    pub time: i64,
    pub batch: u32,
    pub group: u16,
    pub sensor: u16,
    pub quality: Quality,
    pub value: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanEntry {
    pub batch: u32,
    pub group: u16,
    pub frame_offset: u64,
    pub ticks: Range<usize>,
    pub projected_slots: usize,
    pub reference: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub groups: Vec<PlanEntry>,
    pub candidate_batches: usize,
    pub cells_upper_bound: u64,
    pub planning: PlanningWork,
}

#[derive(Clone, Debug, Default)]
pub struct QueryReport {
    pub candidate_batches: usize,
    pub examined_groups: usize,
    pub work_cells: u64,
    pub baseline_cells: u64,
    pub baselines_verified: usize,
    pub decoded_groups: usize,
    pub selected: Tally,
    pub emitted_rows: usize,
    pub limit_hit: bool,
    pub findings: Vec<Finding>,
}

impl QueryReport {
    pub fn is_complete(&self) -> bool {
        !self.limit_hit && self.findings.is_empty()
    }
}

impl<R: Read + Seek> Archive<R> {
    pub fn plan(&self, options: &QueryOptions) -> Result<Plan> {
        let projection = Projection::new(&options.sensors, self.catalog())?;
        cap(options.row_limit, self.limits().rows, 0, "requested row limit")?;
        let mut plan = Plan {
            groups: Vec::new(),
            candidate_batches: 0,
            cells_upper_bound: 0,
            planning: PlanningWork::default(),
        };
        let mut matching_grids = 0;
        let mut groups_considered = 0;
        let mut work = self.intervals.visit(options.window, |id| {
            let batch = self.batch(id).expect("interval tree batch");
            let ticks = batch.header.grid.select(options.window);
            if ticks.is_empty() {
                return;
            }
            matching_grids += 1;
            groups_considered += batch.groups.len();
            if !has_selection(batch, &projection) {
                return;
            }
            let begun = plan.groups.len();
            for span in &batch.groups {
                let projected_slots = projection.width(span.group);
                if projected_slots == 0 {
                    continue;
                }
                plan.cells_upper_bound = plan.cells_upper_bound.saturating_add(
                    (ticks.len() as u64).saturating_mul(projected_slots as u64)
                );
                plan.groups.push(PlanEntry {
                    batch: batch.header.id,
                    group: span.group,
                    frame_offset: batch.frame.offset,
                    ticks: ticks.clone(),
                    projected_slots,
                    reference: span.baseline,
                });
            }
            if plan.groups.len() > begun {
                plan.candidate_batches += 1;
            }
        });
        work.matching_grids = matching_grids;
        work.groups_considered = groups_considered;
        plan.planning = work;
        Ok(plan)
    }

    pub fn query(
        &mut self,
        options: &QueryOptions,
        mut output: impl FnMut(Row) -> Result<()>
    ) -> Result<QueryReport> {
        let plan = self.plan(options)?;
        let projection = Projection::new(&options.sensors, self.catalog())?;
        let mut report = QueryReport {
            candidate_batches: plan.candidate_batches,
            findings: self
                .findings()
                .iter()
                .filter(|finding| finding.location != Location::Directory)
                .cloned()
                .collect(),
            ..QueryReport::default()
        };
        let mut current: Option<Batch> = None;
        let mut budget = DecodeWork::new(self.limits().work_cells);
        let mut charged_baselines = BTreeSet::new();
        for entry in plan.groups {
            if current.as_ref().map(|batch| batch.header.id) != Some(entry.batch) {
                current = self.batch(entry.batch).cloned();
            }
            let batch = current.as_ref().expect("plan references existing batch");
            let span = batch.group(entry.group).expect("plan references an existing group");
            let width = self.catalog().group_width(entry.group, batch.frame.body())?;
            let group_origin = batch.frame.body() + (span.relative as u64);
            // A referenced baseline is decoded once per opened archive: its
            // cells enter this query's budget on first verification, and every
            // later consumer reuses it for free. Each group still pays for its
            // own decode, including delta groups sharing a baseline.
            if let Some(baseline_id) = span.baseline {
                if charged_baselines.insert(baseline_id) &&
                    !self.baseline_is_cached(baseline_id)
                {
                    let registered = self
                        .registered()
                        .iter()
                        .find(|record| record.identity.id == baseline_id)
                        .expect("group table reference is registered");
                    let cells = registered
                        .identity
                        .geometry
                        .cells(self.limits(), registered.frame.body());
                    let cells = match cells {
                        Ok(cells) => cells as u64,
                        Err(fault) => {
                            report.findings.push(
                                Finding::new(
                                    Location::Group(entry.batch, entry.group, Some(baseline_id)),
                                    fault
                                )
                            );
                            break;
                        }
                    };
                    if let Err(fault) = budget.charge(cells, registered.frame.body()) {
                        report.findings.push(
                            Finding::new(
                                Location::Group(entry.batch, entry.group, Some(baseline_id)),
                                fault
                            )
                        );
                        break;
                    }
                    report.baseline_cells = report.baseline_cells.saturating_add(cells);
                    report.baselines_verified += 1;
                }
            }
            let cost = u64::from(width) * u64::from(batch.header.grid.ticks());
            if let Err(fault) = budget.charge(cost, group_origin) {
                report.findings.push(
                    Finding::new(Location::Group(entry.batch, entry.group, entry.reference), fault)
                );
                break;
            }
            report.work_cells = budget.used();
            report.examined_groups += 1;
            let decoded = match self.decode_detached(batch, span) {
                Ok(group) => group,
                Err(fault) => {
                    report.findings.push(
                        Finding::new(
                            Location::Group(entry.batch, entry.group, entry.reference),
                            fault
                        )
                    );
                    continue;
                }
            };
            report.decoded_groups += 1;
            let sensors = &self
                .catalog()
                .group(entry.group)
                .expect("decoded group belongs to catalog").sensors;
            for (tick, slot, quality, value) in decoded.samples(entry.ticks.start) {
                if tick >= entry.ticks.end {
                    break;
                }
                if !projection.contains(entry.group, slot) {
                    continue;
                }
                if options.only_present && quality != Quality::Present {
                    report.selected.add(quality);
                    continue;
                }
                if report.emitted_rows == options.row_limit {
                    report.limit_hit = true;
                    return Ok(report);
                }
                report.selected.add(quality);
                let time = batch.header.grid.at(tick).expect("validated tick inside batch");
                output(Row {
                    time,
                    batch: entry.batch,
                    group: entry.group,
                    sensor: sensors[slot],
                    quality,
                    value,
                })?;
                report.emitted_rows += 1;
            }
        }
        Ok(report)
    }
}
