use crate::bits::{ cap, Code, Fault, Result };
use crate::index::{ Archive, Location, ParcelWriter, Projection, QueryOptions };
use crate::mask::{ Mask, Preference };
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
    let plan = archive.plan(options)?;
    if plan.cells_upper_bound > (options.row_limit as u64) {
        return Err(Fault::new(Code::Limit, 0, "slice cell budget is smaller than the projection"));
    }
    let projection = Projection::new(&options.sensors, archive.catalog())?;
    let catalog = selected_catalog(archive.catalog(), &projection, &limits)?;
    let mut entries = BTreeMap::new();
    for entry in plan.groups {
        entries.entry(entry.batch).or_insert_with(Vec::new).push(entry);
    }
    let mut writer = ParcelWriter::start(out, &limits)?;
    writer.event(TextEvent::Catalog(catalog))?;
    let mut report = SliceReport::default();
    let mut budget = DecodeWork::new(limits.work_cells);
    for (batch, selections) in entries {
        let original = archive.batch(batch).expect("slice plan batch").header;
        let ticks = selections[0].ticks.clone();
        let first = original.grid
            .at(ticks.start)
            .ok_or_else(|| Fault::new(Code::Bounds, 0, "slice starts outside batch grid"))?;
        let grid = Grid::new(first, original.grid.step(), ticks.len() as u32, &limits, 0)?;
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
    writer.finish()?;
    Ok(report)
}
