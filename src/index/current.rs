use super::intervals::has_selection;
use super::{
    Archive,
    Finding,
    Location,
    PlanEntry,
    PlanningWork,
    Projection,
    QueryOptions,
    QueryReport,
    Row,
};
use crate::bits::{ cap, Result };
use crate::mask::Quality;
use crate::parcel::{ DecodeWork, DecodedGroup };
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

/// One authoritative sample: the newest batch record for a group at an exact
/// sampling instant.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CurrentCell {
    pub time: i64,
    pub group: u16,
    pub batch: u32,
    pub tick: usize,
}

#[derive(Clone, Debug)]
pub struct CurrentPlan {
    /// Winning cells ordered by group number, then exact sampling time.
    pub cells: Vec<CurrentCell>,
    /// Independent contiguous tick runs per group and batch, ordered by group.
    pub groups: Vec<PlanEntry>,
    pub candidate_batches: usize,
    pub cells_upper_bound: u64,
    pub planning: PlanningWork,
}

/// A decoded group plus the running count of present cells before each tick,
/// so a single authoritative cell can be addressed without walking the mask
/// from its first tick on every read.
struct Loaded {
    decoded: DecodedGroup,
    width: usize,
    values_before_tick: Vec<usize>,
}

impl Loaded {
    fn new(decoded: DecodedGroup) -> Self {
        let width = decoded.width;
        let ticks = decoded.tick_count();
        let mut values_before_tick = Vec::with_capacity(ticks + 1);
        let mut present = 0_usize;
        values_before_tick.push(0);
        for tick in 0..ticks {
            let start = tick * width;
            for state in &decoded.mask.states()[start..start + width] {
                if *state == Quality::Present {
                    present += 1;
                }
            }
            values_before_tick.push(present);
        }
        Self { decoded, width, values_before_tick }
    }

    /// Reads the measurement ordinal for one projected slot of one tick.
    fn sample(&self, tick: usize, slot: usize) -> (Quality, Option<i32>) {
        let index = tick * self.width + slot;
        let quality = self.decoded.mask.states()[index];
        if quality != Quality::Present {
            return (quality, None);
        }
        let mut ordinal = self.values_before_tick[tick];
        for state in &self.decoded.mask.states()[tick * self.width..index] {
            if *state == Quality::Present {
                ordinal += 1;
            }
        }
        (quality, self.decoded.values.get(ordinal).copied())
    }
}

impl<R: Read + Seek> Archive<R> {
    /// Selects, for every projected group and every exact sampling instant in
    /// the window, the record whose batch number is greatest. Different
    /// instants and different groups keep the batches that own those cells.
    pub fn current_plan(&self, options: &QueryOptions) -> Result<CurrentPlan> {
        let projection = Projection::new(&options.sensors, self.catalog())?;
        cap(options.row_limit, self.limits().rows, 0, "requested row limit")?;
        let window = options.window;
        let mut winners = BTreeMap::<(u16, i64), (u32, usize)>::new();
        let mut candidate_batches = 0_usize;
        let mut matching_grids = 0_usize;
        let mut groups_considered = 0_usize;
        let mut planning = self.intervals.visit(window, |id| {
            let batch = self.batch(id).expect("interval tree batch");
            let ticks = batch.header.grid.select(window);
            if ticks.is_empty() {
                return;
            }
            matching_grids += 1;
            groups_considered += batch.groups.len();
            if !has_selection(batch, &projection) {
                return;
            }
            candidate_batches += 1;
            let number = batch.header.id;
            for span in &batch.groups {
                if projection.width(span.group) == 0 {
                    continue;
                }
                for tick in ticks.clone() {
                    let Some(time) = batch.header.grid.at(tick) else {
                        continue;
                    };
                    let winner = winners.entry((span.group, time)).or_insert((number, tick));
                    if number > winner.0 {
                        *winner = (number, tick);
                    }
                }
            }
        });
        planning.matching_grids = matching_grids;
        planning.groups_considered = groups_considered;

        let mut cells: Vec<CurrentCell> = winners
            .iter()
            .map(|(&(group, time), &(batch, tick))| CurrentCell { time, group, batch, tick })
            .collect();
        cells.sort_by_key(|cell| (cell.time, cell.group));

        let mut ordered = cells.clone();
        ordered.sort_by_key(|cell| (cell.group, cell.time));
        let mut groups = Vec::new();
        let mut cells_upper_bound = 0_u64;
        let mut index = 0;
        while index < ordered.len() {
            let group = ordered[index].group;
            let batch = ordered[index].batch;
            let mut end = index + 1;
            while
                end < ordered.len() &&
                ordered[end].group == group &&
                ordered[end].batch == batch
            {
                end += 1;
            }
            let width = projection.width(group) as u64;
            let batch_view = self.batch(batch).expect("winning batch exists");
            let span = batch_view.group(group).expect("winning group exists");
            let mut run_start = index;
            for cursor in index + 1..=end {
                let closes =
                    cursor == end ||
                    ordered[cursor].tick != ordered[cursor - 1].tick.saturating_add(1);
                if !closes {
                    continue;
                }
                let run = &ordered[run_start..cursor];
                cells_upper_bound = cells_upper_bound
                    .saturating_add((run.len() as u64).saturating_mul(width));
                groups.push(PlanEntry {
                    batch,
                    group,
                    frame_offset: batch_view.frame.offset,
                    ticks: run[0].tick..(run[run.len() - 1].tick + 1),
                    projected_slots: width as usize,
                    reference: span.baseline,
                });
                run_start = cursor;
            }
            index = end;
        }
        groups.sort_by_key(|entry| (entry.ticks.start, entry.group, entry.batch));
        Ok(CurrentPlan {
            cells,
            groups,
            candidate_batches,
            cells_upper_bound,
            planning,
        })
    }

    /// Streams the authoritative view. Rows walk sampling instants, then
    /// groups by number, then slots. A winning record that cannot be decoded
    /// yields a finding and stays unresolved; an older record is never
    /// substituted for it.
    pub fn query_current(
        &mut self,
        options: &QueryOptions,
        mut output: impl FnMut(Row) -> Result<()>
    ) -> Result<QueryReport> {
        let plan = self.current_plan(options)?;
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
        let mut budget = DecodeWork::new(self.limits().work_cells);
        let mut loaded = BTreeMap::<(u32, u16), Option<Loaded>>::new();
        'cells: for cell in plan.cells {
            let key = (cell.batch, cell.group);
            if !loaded.contains_key(&key) {
                let batch = self.batch(cell.batch).cloned().expect("winning batch exists");
                let span = batch.group(cell.group).cloned().expect("winning group exists");
                let width = self.catalog().group_width(cell.group, batch.frame.body())?;
                let cost = u64::from(width) * u64::from(batch.header.grid.ticks());
                if let Err(fault) = budget.charge(
                    cost,
                    batch.frame.body() + (span.relative as u64)
                ) {
                    report.findings.push(
                        Finding::new(
                            Location::Group(cell.batch, cell.group, span.baseline),
                            fault
                        )
                    );
                    break 'cells;
                }
                report.work_cells = budget.used();
                report.examined_groups += 1;
                let entry = match self.decode_detached(&batch, &span) {
                    Ok(decoded) => {
                        report.decoded_groups += 1;
                        Some(Loaded::new(decoded))
                    }
                    Err(fault) => {
                        report.findings.push(
                            Finding::new(
                                Location::Group(cell.batch, cell.group, span.baseline),
                                fault
                            )
                        );
                        None
                    }
                };
                loaded.insert(key, entry);
            }
            let Some(decoded) = loaded.get(&key).and_then(Option::as_ref) else {
                continue;
            };
            let sensors = &self
                .catalog()
                .group(cell.group)
                .expect("winning group belongs to catalog").sensors;
            for (slot, &sensor) in sensors.iter().enumerate() {
                if !projection.contains(cell.group, slot) {
                    continue;
                }
                let (quality, value) = decoded.sample(cell.tick, slot);
                if options.only_present && quality != Quality::Present {
                    report.selected.add(quality);
                    continue;
                }
                if report.emitted_rows == options.row_limit {
                    report.limit_hit = true;
                    return Ok(report);
                }
                report.selected.add(quality);
                output(Row {
                    time: cell.time,
                    batch: cell.batch,
                    group: cell.group,
                    sensor,
                    quality,
                    value,
                })?;
                report.emitted_rows += 1;
            }
        }
        Ok(report)
    }
}
