use crate::bits::{ cap, Code, Fault, Result };
use crate::index::{ Archive, Location, ParcelWriter, PlanEntry, Projection, QueryOptions };
use crate::mask::{ Mask, Preference, Quality };
use crate::parcel::{
    BatchHeader,
    Catalog,
    CatalogBuilder,
    DecodeWork,
    Grid,
    GroupInput,
    TextEvent,
};
use std::collections::BTreeMap;
use std::io::{ Read, Seek, Write };
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SliceReport {
    pub batches: usize,
    pub groups: usize,
    pub cells: usize,
    pub present_values: usize,
}

fn selected_catalog(
    catalog: &Catalog,
    projection: &Projection,
    limits: &crate::bits::Limits
) -> Result<Catalog> {
    let mut builder = CatalogBuilder::default();
    for group in catalog.groups() {
        let wanted: Vec<_> = group.sensors
            .iter()
            .copied()
            .enumerate()
            .filter(|(position, _)| projection.contains(group.id, *position))
            .map(|(_, sensor)| sensor)
            .collect();
        if wanted.is_empty() {
            continue;
        }
        for &id in &wanted {
            let sensor = catalog.sensor(id).expect("group owns an existing sensor");
            builder.sensor(id, &sensor.name, limits, 0)?;
        }
        builder.group(group.id, wanted, limits, 0)?;
    }
    builder.finish(0)
}

pub fn slice_archive<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    out: W,
    options: &QueryOptions
) -> Result<SliceReport> {
    if
        let Some(finding) = archive
            .findings()
            .iter()
            .find(|finding| finding.location != Location::Directory)
    {
        return Err(finding.fault.clone());
    }
    let limits = archive.limits().clone();
    let projection = Projection::new(&options.sensors, archive.catalog())?;
    let catalog = selected_catalog(archive.catalog(), &projection, &limits)?;
    let mut writer = ParcelWriter::start(out, &limits)?;
    writer.event(TextEvent::Catalog(catalog))?;
    let report = if options.current {
        slice_current(archive, &mut writer, options, &projection, &limits)?
    } else {
        slice_history(archive, &mut writer, options, &projection, &limits)?
    };
    writer.finish()?;
    Ok(report)
}

fn slice_history<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    writer: &mut ParcelWriter<W>,
    options: &QueryOptions,
    projection: &Projection,
    limits: &crate::bits::Limits
) -> Result<SliceReport> {
    let plan = archive.plan(options)?;
    if plan.cells_upper_bound > (options.row_limit as u64) {
        return Err(Fault::new(Code::Limit, 0, "slice cell budget is smaller than the projection"));
    }
    let mut entries = BTreeMap::new();
    for entry in plan.groups {
        entries.entry(entry.batch).or_insert_with(Vec::new).push(entry);
    }
    let mut report = SliceReport::default();
    let mut budget = DecodeWork::new(limits.work_cells);
    for (batch, selections) in entries {
        let original = archive.batch(batch).expect("slice plan batch").header;
        let ticks = selections[0].ticks.clone();
        let first = original.grid
            .at(ticks.start)
            .ok_or_else(|| Fault::new(Code::Bounds, 0, "slice starts outside batch grid"))?;
        let grid = Grid::new(first, original.grid.step(), ticks.len() as u32, limits, 0)?;
        let mut groups = Vec::with_capacity(selections.len());
        let mut staged_bytes = 0_usize;
        for entry in selections {
            let width = archive.catalog().group_width(entry.group, entry.frame_offset)?;
            budget.charge(u64::from(width) * u64::from(original.grid.ticks()), entry.frame_offset)?;
            let decoded = archive.decode(batch, entry.group)?;
            let expected = ticks.len().saturating_mul(entry.projected_slots);
            cap(expected, limits.cells, entry.frame_offset, "slice group cells")?;
            staged_bytes = staged_bytes.saturating_add(expected.saturating_mul(5));
            cap(
                staged_bytes,
                limits.frame_bytes.saturating_mul(8),
                entry.frame_offset,
                "slice staging bytes"
            )?;
            let mut states = Vec::with_capacity(expected);
            let mut values = Vec::new();
            for (tick, slot, state, value) in decoded.samples(ticks.start) {
                if tick >= ticks.end {
                    break;
                }
                if projection.contains(entry.group, slot) {
                    states.push(state);
                    values.extend(value);
                }
            }
            report.cells += states.len();
            report.present_values += values.len();
            groups.push(GroupInput {
                group: entry.group,
                preference: Preference::Auto,
                mask: Mask::new(states),
                values,
            });
        }
        report.groups += groups.len();
        writer.event(TextEvent::Batch(BatchHeader { id: batch, grid }, groups))?;
        report.batches += 1;
    }
    Ok(report)
}

/// Materializes the authoritative view. Each source batch keeps its number and
/// gains one batch spanning every tick it wins for any projected group. Gaps
/// where a newer batch owns a group are filled with suppressed cells carrying
/// no value; on reopen those cells are shadowed by the newer batch, so the
/// current query sees the same rows.
fn slice_current<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    writer: &mut ParcelWriter<W>,
    options: &QueryOptions,
    projection: &Projection,
    limits: &crate::bits::Limits
) -> Result<SliceReport> {
    let plan = archive.current_plan(options)?;
    if plan.cells_upper_bound > (options.row_limit as u64) {
        return Err(Fault::new(Code::Limit, 0, "slice cell budget is smaller than the projection"));
    }
    let mut by_batch: BTreeMap<u32, Vec<PlanEntry>> = BTreeMap::new();
    for entry in plan.groups {
        by_batch.entry(entry.batch).or_insert_with(Vec::new).push(entry);
    }
    let mut report = SliceReport::default();
    let mut budget = DecodeWork::new(limits.work_cells);
    for (batch, entries) in by_batch {
        let original = archive.batch(batch).expect("slice plan batch").header;
        let first_tick = entries.iter().map(|entry| entry.ticks.start).min().unwrap_or(0);
        let last_tick = entries.iter().map(|entry| entry.ticks.end).max().unwrap_or(0);
        let first = original.grid
            .at(first_tick)
            .ok_or_else(|| Fault::new(Code::Bounds, 0, "slice starts outside batch grid"))?;
        let grid = Grid::new(
            first,
            original.grid.step(),
            (last_tick - first_tick) as u32,
            limits,
            0
        )?;
        let mut runs = BTreeMap::<u16, Vec<Range<usize>>>::new();
        for entry in entries {
            runs.entry(entry.group).or_default().push(entry.ticks);
        }
        let mut groups = Vec::with_capacity(runs.len());
        for (group, ranges) in runs {
            let projected = projection.width(group);
            let expected = (last_tick - first_tick).saturating_mul(projected);
            cap(expected, limits.cells, 0, "slice group cells")?;
            budget.charge(
                u64::from(archive.catalog().group_width(group, 0)?) *
                    u64::from(original.grid.ticks()),
                0
            )?;
            let decoded = archive.decode(batch, group)?;
            let mut states = Vec::with_capacity(expected);
            let mut values = Vec::new();
            for (tick, slot, state, value) in decoded.samples(first_tick) {
                if tick >= last_tick {
                    break;
                }
                if !projection.contains(group, slot) {
                    continue;
                }
                if ranges.iter().any(|range| range.contains(&tick)) {
                    states.push(state);
                    values.extend(value);
                } else {
                    states.push(Quality::Suppressed);
                }
            }
            report.cells += states.len();
            report.present_values += values.len();
            groups.push(GroupInput {
                group,
                preference: Preference::Auto,
                mask: Mask::new(states),
                values,
            });
        }
        report.groups += groups.len();
        writer.event(TextEvent::Batch(BatchHeader { id: batch, grid }, groups))?;
        report.batches += 1;
    }
    Ok(report)
}
