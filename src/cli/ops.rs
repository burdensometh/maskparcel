use super::args::MigrateOrder;
use super::display::{ difference, finding, line, maybe, row, tally };
use maskparcel::bits::{ Code, Fault, Limits, Result };
use maskparcel::index::{ import, Archive, Finding, Location, QueryOptions };
use maskparcel::verify::{
    atomic_output,
    audit,
    compare as reconcile,
    migrate_archive,
    reindex as replace_directory,
    slice_archive,
    unpack as emit_source,
    BatchSummary,
    GroupSummary,
    SlotOrder,
};
use std::fs::File;
use std::io::{ self, BufReader, BufWriter, Write };
use std::path::Path;

fn open_file(path: &str) -> Result<File> {
    File::open(path).map_err(|error| Fault::new(Code::Io, 0, format!("{path}: {error}")))
}

fn open_archive(path: &str, limits: &Limits) -> Result<Archive<File>> {
    Archive::open(open_file(path)?, limits.clone())
}

fn reports(findings: &[Finding]) -> Result<()> {
    let mut errors = io::stderr().lock();
    for item in findings {
        finding(&mut errors, item)?;
    }
    Ok(())
}

pub fn pack(input: &str, output: &str, limits: &Limits) -> Result<u8> {
    atomic_output(Path::new(output), |writer| {
        if input == "-" {
            import(io::stdin().lock(), &mut *writer, limits)?;
        } else {
            import(BufReader::new(open_file(input)?), &mut *writer, limits)?;
        }
        Ok(())
    })?;
    Ok(0)
}

pub fn unpack(input: &str, output: &str, keep: bool, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    if output == "-" {
        let mut stdout = BufWriter::new(io::stdout().lock());
        emit_source(&mut archive, &mut stdout, keep)?;
    } else {
        atomic_output(Path::new(output), |out| emit_source(&mut archive, out, keep))?;
    }
    Ok(0)
}

pub fn reindex(input: &str, output: &str, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let report = atomic_output(Path::new(output), |out| replace_directory(&mut archive, out))?;
    line(
        &mut io::stdout().lock(),
        format_args!(
            "reindexed\tretained-bytes={}\tretained-frames={}\tentries={}\tarchive-bytes={}",
            report.retained_bytes,
            report.retained_frames,
            report.directory_entries,
            report.archive_bytes
        )
    )?;
    Ok(0)
}

pub fn check(input: &str, details: usize, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let audit = audit(&mut archive);
    let stats = &audit.stats;
    let mut out = io::stdout().lock();
    line(
        &mut out,
        format_args!(
            "check\t{}\tdirectory={}\tbytes={}\tbaselines={}\tused-ids={}\tbatches={}\tgroups={}\thealthy={}\tblocked={}\trejected={}\tvalues={}\twork-cells={}\tissues={}\thalted={}",
            if audit.is_healthy() {
                "ok"
            } else {
                "failed"
            },
            audit.directory.label(),
            stats.archived_bytes,
            stats.baseline_records,
            stats.implicated_baselines,
            stats.batch_records,
            stats.group_records,
            stats.healthy_groups,
            stats.blocked_groups,
            stats.rejected_groups,
            stats.values,
            stats.work_cells,
            audit.findings.len(),
            audit.scan_halted
        )
    )?;
    let [p, s, d, o] = tally(stats.quality);
    line(&mut out, format_args!("quality\tpresent={p}\tsensor={s}\tdropped={d}\tsuppressed={o}"))?;
    for item in audit.findings.iter().take(details) {
        finding(&mut out, item)?;
    }
    if audit.findings.len() > details {
        line(&mut out, format_args!("omitted\t{}", audit.findings.len() - details))?;
    }
    Ok(if audit.is_healthy() { 0 } else { 2 })
}

pub fn manifest(input: &str, entries: bool, limits: &Limits) -> Result<u8> {
    let archive = open_archive(input, limits)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let (extent, frames) = archive.trusted_extent();
    line(
        &mut out,
        format_args!(
            "archive\tbytes={}\ttrusted-bytes={extent}\tdata-frames={frames}\tdirectory={}",
            archive.archived_bytes(),
            archive.directory_state().label()
        )
    )?;
    for sensor in archive.catalog().sensors() {
        let (group, slot) = archive.catalog().lookup(sensor.id).expect("sensor has slot");
        line(&mut out, format_args!("sensor\t{}\t{}\t{group}\t{slot}", sensor.id, sensor.name))?;
    }
    for batch in archive.batches().map(BatchSummary::from) {
        line(
            &mut out,
            format_args!(
                "batch\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                batch.number,
                batch.start,
                batch.until,
                batch.step,
                batch.ticks,
                batch.offset,
                batch.group_count
            )
        )?;
    }
    if entries {
        for entry in archive.directory().entries() {
            line(
                &mut out,
                format_args!(
                    "entry\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    entry.kind.label(),
                    entry.id,
                    entry.group,
                    entry.location,
                    entry.from,
                    entry.until,
                    entry.reference
                )
            )?;
        }
    }
    out.flush().map_err(|error| Fault::io(0, error))?;
    reports(archive.findings())?;
    Ok(if archive.findings().is_empty() { 0 } else { 2 })
}

pub fn footprint(input: &str, limits: &Limits) -> Result<u8> {
    let archive = open_archive(input, limits)?;
    let sizes = maskparcel::verify::footprint(&archive)?;
    let mut out = BufWriter::new(io::stdout().lock());
    line(
        &mut out,
        format_args!(
            "footprint\tbytes={}\tpreamble={}\tframes={}\tcatalog={}\tbaselines={}\ttables={}\tdirectory={}\tmasks={}\tvalues={}\tunexplained={}",
            sizes.archive_bytes,
            sizes.preamble_bytes,
            sizes.envelope_bytes,
            sizes.catalog_bytes,
            sizes.baseline_bytes,
            sizes.group_table_bytes,
            sizes.directory_bytes,
            sizes.mask_bytes(),
            sizes.value_bytes(),
            sizes.unexplained_bytes
        )
    )?;
    for (codec, usage) in [
        ("packed", sizes.packed),
        ("runs", sizes.runs),
        ("delta-runs", sizes.delta),
    ] {
        line(
            &mut out,
            format_args!(
                "codec\t{codec}\t{}\t{}\t{}\t{}\t{}",
                usage.groups,
                usage.cells,
                usage.encoded_mask_bytes,
                usage.value_bytes,
                usage.packed_equivalent_bytes
            )
        )?;
    }
    for group in &sizes.groups {
        line(
            &mut out,
            format_args!(
                "group-bytes\t{}\t{}\t{}\t{}\t{}\t{}",
                group.group,
                group.sensors,
                group.independent.encoded_mask_bytes,
                group.referenced.encoded_mask_bytes,
                group.independent.value_bytes,
                group.referenced.value_bytes
            )
        )?;
    }
    out.flush().map_err(|error| Fault::io(0, error))?;
    reports(archive.findings())?;
    Ok(if sizes.has_unexplained_bytes() || !archive.findings().is_empty() { 2 } else { 0 })
}

pub fn group(input: &str, number: u32, group: u16, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let decoded = archive.decode(number, group)?;
    let batch = archive.batch(number).expect("decoded batch exists");
    let summary = GroupSummary::from_group(batch, &decoded).expect("decoded group exists");
    let [p, s, d, o] = tally(summary.quality);
    let span = batch.group(group).expect("group belongs to batch");
    line(
        &mut io::stdout().lock(),
        format_args!(
            "group\t{number}\t{group}\t{}\t{}\t{}\t{}\t{p}\t{s}\t{d}\t{o}\t{}",
            span.codec.label(),
            maybe(summary.baseline),
            summary.span,
            summary.encoded_bytes,
            summary.values
        )
    )?;
    Ok(0)
}

pub fn dependencies(input: &str, requested: Option<u32>, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let checked = audit(&mut archive);
    let records: std::collections::BTreeMap<_, _> = archive
        .registered()
        .iter()
        .map(|record| (record.identity.id, record))
        .collect();
    let mut ids: std::collections::BTreeSet<_> = records
        .keys()
        .chain(checked.baseline_uses.keys())
        .copied()
        .collect();
    if let Some(id) = requested {
        if !ids.contains(&id) {
            return Err(
                Fault::new(Code::Input, 0, format!("baseline {id} does not occur in this archive"))
            );
        }
        ids.retain(|number| *number == id);
    }
    let mut out = BufWriter::new(io::stdout().lock());
    for id in ids {
        let usage = checked.baseline_uses.get(&id);
        let record = records.get(&id);
        line(
            &mut out,
            format_args!(
                "reference\t{id}\t{}\t{}\t{}",
                maybe(record.map(|entry| entry.frame.offset)),
                maybe(record.map(|entry| entry.identity.geometry.group)),
                usage.map_or(0, Vec::len)
            )
        )?;
        if let Some(usage) = usage {
            for &(batch, group) in usage {
                line(&mut out, format_args!("uses\t{id}\t{batch}\t{group}"))?;
            }
        }
    }
    out.flush().map_err(|error| Fault::io(0, error))?;
    let related: Vec<_> = checked.findings
        .into_iter()
        .filter(|finding| {
            match finding.location {
                Location::Baseline(id) | Location::Group(_, _, Some(id)) => {
                    requested.is_none() || requested == Some(id)
                }
                Location::Archive | Location::Frame(_) => true,
                _ => false,
            }
        })
        .collect();
    reports(&related)?;
    Ok(if related.is_empty() { 0 } else { 2 })
}

pub fn query(input: &str, options: QueryOptions, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let mut output = BufWriter::new(io::stdout().lock());
    line(&mut output, format_args!("time\tbatch\tgroup\tsensor\tquality\tvalue"))?;
    let report = archive.query(&options, |item| row(&mut output, item))?;
    output.flush().map_err(|error| Fault::io(0, error))?;
    reports(&report.findings)?;
    if report.limit_hit {
        line(&mut io::stderr().lock(), format_args!("limit\trows\t{}", report.emitted_rows))?;
    }
    Ok(if report.limit_hit { 3 } else if report.is_complete() { 0 } else { 2 })
}

pub fn plan(input: &str, options: QueryOptions, limits: &Limits) -> Result<u8> {
    let archive = open_archive(input, limits)?;
    let plan = archive.plan(&options)?;
    let mut out = BufWriter::new(io::stdout().lock());
    line(
        &mut out,
        format_args!(
            "plan\tbatches={}\tgroups={}\tcells={}\tdirectory={}",
            plan.candidate_batches,
            plan.groups.len(),
            plan.cells_upper_bound,
            archive.directory_state().label()
        )
    )?;
    let work = plan.planning;
    line(
        &mut out,
        format_args!(
            "work\tnodes={}\tintervals={}\tgrids={}\tgroups={}",
            work.tree_nodes,
            work.candidate_batches,
            work.matching_grids,
            work.groups_considered
        )
    )?;
    for entry in plan.groups {
        line(
            &mut out,
            format_args!(
                "read\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                entry.batch,
                entry.group,
                entry.frame_offset,
                entry.ticks.start,
                entry.ticks.end,
                entry.projected_slots,
                maybe(entry.reference)
            )
        )?;
    }
    out.flush().map_err(|error| Fault::io(0, error))?;
    reports(archive.findings())?;
    Ok(if archive.scan_halted() { 2 } else { 0 })
}

pub fn coverage(input: &str, options: QueryOptions, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let report = archive.coverage(options)?;
    let mut out = BufWriter::new(io::stdout().lock());
    line(
        &mut out,
        format_args!(
            "sensor\tplanned\tdecoded\tunresolved\tpresent\tsensor-missing\tdropped\tsuppressed\tfirst\tlast\tmin\tmax\tsum"
        )
    )?;
    for item in &report.sensors {
        let [p, s, d, o] = tally(item.quality);
        line(
            &mut out,
            format_args!(
                "{}\t{}\t{}\t{}\t{p}\t{s}\t{d}\t{o}\t{}\t{}\t{}\t{}\t{}",
                item.sensor,
                item.planned_cells,
                item.decoded_cells,
                item.unresolved(),
                maybe(item.earliest),
                maybe(item.latest),
                maybe(item.minimum),
                maybe(item.maximum),
                item.sum
            )
        )?;
    }
    out.flush().map_err(|error| Fault::io(0, error))?;
    reports(&report.findings)?;
    Ok(if report.complete { 0 } else { 2 })
}

pub fn slice(input: &str, output: &str, options: QueryOptions, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let report = atomic_output(Path::new(output), |out|
        slice_archive(&mut archive, out, &options)
    )?;
    line(
        &mut io::stdout().lock(),
        format_args!(
            "slice\tbatches={}\tgroups={}\tcells={}\tvalues={}",
            report.batches,
            report.groups,
            report.cells,
            report.present_values
        )
    )?;
    Ok(0)
}

pub fn compare(left: &str, right: &str, details: usize, limits: &Limits) -> Result<u8> {
    let mut left = open_archive(left, limits)?;
    let mut right = open_archive(right, limits)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let report = reconcile(&mut left, &mut right, details, |item| difference(&mut out, &item))?;
    line(
        &mut out,
        format_args!(
            "compare\tbatches={}\tgroups={}\tcells={}\tdifferences={}\tomitted={}",
            report.compared_batches,
            report.compared_groups,
            report.compared_cells,
            report.observed_differences,
            report.omitted_differences
        )
    )?;
    out.flush().map_err(|error| Fault::io(0, error))?;
    Ok(if report.observed_differences == 0 { 0 } else { 2 })
}

pub fn migrate(input: &str, output: &str, order: MigrateOrder, limits: &Limits) -> Result<u8> {
    let mut archive = open_archive(input, limits)?;
    let slot_order = {
        let spec_text = match order {
            MigrateOrder::Text(text) => match std::fs::read_to_string(&text) {
                // `--order` accepts inline specification text; if the value
                // names an existing file, treat it as the order file too.
                Ok(contents) if SlotOrder::parse(&contents, limits).is_ok() => contents,
                _ => text,
            },
            MigrateOrder::File(path) => std::fs::read_to_string(&path)
                .map_err(|error| Fault::new(Code::Input, 0, format!("order file {path}: {error}")))?,
            MigrateOrder::Positional(token) => match std::fs::read_to_string(&token) {
                // An existing path is an order file; otherwise the token itself is
                // inline specification text.
                Ok(content) => content,
                Err(_) => token,
            },
        };
        SlotOrder::parse(&spec_text, limits)?
    };
    if slot_order.is_empty() {
        return Err(Fault::new(
            Code::Input,
            0,
            "slot order contains no group declarations",
        ));
    }
    // All verification and rewriting happens inside the staging writer; a
    // returned error (bad baseline, invalid order, limit) removes the staging
    // file and leaves any existing output target byte-for-byte in place.
    let report = atomic_output(Path::new(output), |out| {
        migrate_archive(&mut archive, out, &slot_order)
    })?;
    line(
        &mut io::stdout().lock(),
        format_args!(
            "migrate\tbaselines={}\tbatches={}\tgroups={}\tcells={}\tvalues={}\treordered-groups={}\tunchanged-groups={}",
            report.baselines,
            report.batches,
            report.groups,
            report.cells,
            report.present_values,
            report.reordered_groups,
            report.unchanged_groups
        )
    )?;
    Ok(0)
}
