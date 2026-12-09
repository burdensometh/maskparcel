use super::{BatchHeader, Catalog, CatalogBuilder, Grid, GroupInput};
use crate::baseline::{Geometry, Identity, Reference};
use crate::bits::{cap, Code, Fault, Limits, Result};
use crate::mask::{Mask, Preference};
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::mem;
use std::str::FromStr;

pub enum TextEvent {
    Catalog(Catalog),
    Reference(Reference),
    Batch(BatchHeader, Vec<GroupInput>),
}

struct Pending {
    header: BatchHeader,
    groups: Vec<GroupInput>,
    group_ids: BTreeSet<u16>,
    worst_case_bytes: usize,
}

fn next_line<R: BufRead>(
    input: &mut R,
    target: &mut Vec<u8>,
    ceiling: usize,
    offset: u64,
) -> Result<bool> {
    target.clear();
    loop {
        let buffer = input.fill_buf().map_err(|error| Fault::io(offset, error))?;
        if buffer.is_empty() {
            return Ok(!target.is_empty());
        }
        let position = buffer.iter().position(|&byte| byte == b'\n');
        let length = position.map_or(buffer.len(), |found| found + 1);
        let new_size = target.len().saturating_add(length);
        cap(new_size, ceiling, offset, "input line bytes")?;
        target.extend_from_slice(&buffer[..length]);
        input.consume(length);
        if position.is_some() {
            return Ok(true);
        }
    }
}

fn input_error(line: usize, offset: u64, message: impl AsRef<str>) -> Fault {
    Fault::new(
        Code::Input,
        offset,
        format!("line {line}: {}", message.as_ref()),
    )
}

fn parse<T: FromStr>(raw: &str, description: &str, line: usize, offset: u64) -> Result<T> {
    raw.parse()
        .map_err(|_| input_error(line, offset, format!("invalid {description}: {raw}")))
}

pub fn consume<R: BufRead>(
    mut input: R,
    limits: &Limits,
    mut emit: impl FnMut(TextEvent) -> Result<()>,
) -> Result<()> {
    let mut scratch = Vec::new();
    let mut byte_offset = 0_u64;
    let maximum_line = limits.cells.saturating_mul(14).saturating_add(16_384);
    let mut line = 0;
    let mut setup = CatalogBuilder::default();
    let mut catalog = None;
    let mut pending: Option<Pending> = None;
    while next_line(&mut input, &mut scratch, maximum_line, byte_offset)? {
        line += 1;
        let origin = byte_offset;
        byte_offset = byte_offset.saturating_add(scratch.len() as u64);
        if byte_offset > limits.archive_bytes.saturating_mul(8) {
            return Err(Fault::new(
                Code::Limit,
                origin,
                "text input bytes exceed import limit",
            ));
        }
        let raw = std::str::from_utf8(&scratch).map_err(|error| {
            input_error(
                line,
                origin + (error.valid_up_to() as u64),
                "input must be UTF-8",
            )
        })?;
        let mut fields = raw.trim().split_ascii_whitespace();
        let directive = match fields.next() {
            Some(field) if !field.starts_with('#') => field,
            _ => {
                continue;
            }
        };
        let args: Vec<_> = fields.by_ref().take(7).collect();
        if args.len() == 7 {
            return Err(input_error(line, origin, "too many fields"));
        }
        if matches!(directive, "base" | "batch") && catalog.is_none() {
            let model = mem::take(&mut setup).finish(origin)?;
            emit(TextEvent::Catalog(model.clone()))?;
            catalog = Some(model);
        }
        let offset_of =
            |field: &str| origin + (((field.as_ptr() as usize) - (raw.as_ptr() as usize)) as u64);
        match (directive, args.as_slice()) {
            ("sensor", [number, name]) if catalog.is_none() => {
                setup.sensor(
                    parse(number, "sensor number", line, origin)?,
                    name,
                    limits,
                    origin,
                )?;
            }
            ("group", [number, members]) if catalog.is_none() => {
                let id = parse(number, "group number", line, origin)?;
                let mut sensors = Vec::new();
                for field in members.split(',') {
                    cap(sensors.len() + 1, limits.sensors, origin, "group width")?;
                    sensors.push(parse(field, "sensor number", line, origin)?);
                }
                setup.group(id, sensors, limits, origin)?;
            }
            ("base", [id, group, count, words]) if pending.is_none() => {
                let model = catalog.as_ref().expect("catalog emitted above");
                let id = parse(id, "baseline number", line, origin)?;
                let group = parse(group, "group number", line, origin)?;
                let ticks = parse(count, "baseline tick count", line, origin)?;
                let width = model.group_width(group, origin)?;
                let geometry = Geometry {
                    group,
                    width,
                    ticks,
                };
                let cells = geometry.cells(limits, origin)?;
                if words.len() != cells {
                    return Err(input_error(
                        line,
                        origin,
                        "baseline mask length does not match its group and ticks",
                    ));
                }
                let mask = Mask::parse(words, cells, offset_of(words))?;
                let reference = Reference::new(
                    Identity {
                        id,
                        parent: 0,
                        geometry,
                    },
                    mask,
                    limits,
                )?;
                emit(TextEvent::Reference(reference))?;
            }
            ("base", [id, group, count, parent, words]) if pending.is_none() => {
                let model = catalog.as_ref().expect("catalog emitted above");
                let id = parse(id, "baseline number", line, origin)?;
                let group = parse(group, "group number", line, origin)?;
                let ticks = parse(count, "baseline tick count", line, origin)?;
                let parent = parse(parent, "parent baseline number", line, origin)?;
                if parent == 0 {
                    return Err(input_error(
                        line,
                        origin,
                        "parent baseline number must be positive",
                    ));
                }
                let width = model.group_width(group, origin)?;
                let geometry = Geometry {
                    group,
                    width,
                    ticks,
                };
                let cells = geometry.cells(limits, origin)?;
                if words.len() != cells {
                    return Err(input_error(
                        line,
                        origin,
                        "baseline mask length does not match its group and ticks",
                    ));
                }
                let mask = Mask::parse(words, cells, offset_of(words))?;
                let reference = Reference::new(
                    Identity {
                        id,
                        parent,
                        geometry,
                    },
                    mask,
                    limits,
                )?;
                emit(TextEvent::Reference(reference))?;
            }
            ("batch", [number, start, step, ticks]) if pending.is_none() => {
                let id = parse(number, "batch number", line, origin)?;
                let start = parse(start, "start time", line, origin)?;
                let step = parse(step, "tick spacing", line, origin)?;
                let ticks = parse(ticks, "tick count", line, origin)?;
                let grid = Grid::new(start, step, ticks, limits, origin)?;
                pending = Some(Pending {
                    header: BatchHeader { id, grid },
                    groups: Vec::new(),
                    group_ids: BTreeSet::new(),
                    worst_case_bytes: 28,
                });
            }
            ("data", [number, encoding, words, raw_values]) => {
                let batch = pending
                    .as_mut()
                    .ok_or_else(|| input_error(line, origin, "data outside batch"))?;
                let model = catalog.as_ref().expect("catalog precedes batch");
                let id = parse(number, "group number", line, origin)?;
                cap(
                    batch.groups.len() + 1,
                    limits.groups,
                    origin,
                    "batch groups",
                )?;
                if !batch.group_ids.insert(id) {
                    return Err(input_error(line, origin, "batch repeats a group"));
                }
                let geometry = Geometry {
                    group: id,
                    width: model.group_width(id, origin)?,
                    ticks: batch.header.grid.ticks(),
                };
                let cells = geometry.cells(limits, origin)?;
                if words.len() != cells {
                    return Err(input_error(
                        line,
                        origin,
                        "data mask length does not match its group and ticks",
                    ));
                }
                let preference = Preference::parse(encoding, offset_of(encoding))?;
                let mask = Mask::parse(words, cells, offset_of(words))?;
                let values = parse_values(raw_values, mask.present(), line, offset_of(raw_values))?;
                batch.worst_case_bytes = batch
                    .worst_case_bytes
                    .saturating_add(24)
                    .saturating_add(cells.saturating_mul(2))
                    .saturating_add(values.len().saturating_mul(4));
                cap(
                    batch.worst_case_bytes,
                    limits.frame_bytes.saturating_mul(8),
                    origin,
                    "uncompressed batch staging bytes",
                )?;
                batch.groups.push(GroupInput {
                    group: id,
                    preference,
                    mask,
                    values,
                });
            }
            ("end", []) => {
                let batch = pending
                    .take()
                    .ok_or_else(|| input_error(line, origin, "end outside batch"))?;
                emit(TextEvent::Batch(batch.header, batch.groups))?;
            }
            _ => {
                return Err(input_error(
                    line,
                    origin,
                    format!("unexpected {directive} in this position"),
                ));
            }
        }
    }
    if pending.is_some() {
        return Err(input_error(line, byte_offset, "end of input inside batch"));
    }
    if catalog.is_none() {
        emit(TextEvent::Catalog(setup.finish(byte_offset)?))?;
    }
    Ok(())
}

fn parse_values(words: &str, expected: usize, line: usize, offset: u64) -> Result<Vec<i32>> {
    let mut result = Vec::with_capacity(expected);
    if words != "-" {
        for field in words.split(',') {
            if result.len() == expected {
                return Err(input_error(
                    line,
                    offset,
                    "too many values for present cells",
                ));
            }
            result.push(parse(field, "measurement", line, offset)?);
        }
    }
    if result.len() != expected {
        return Err(input_error(
            line,
            offset,
            "too few values for present cells",
        ));
    }
    Ok(result)
}

pub fn write_text<W: Write>(out: &mut W, event: &TextEvent) -> Result<()> {
    fn push<W: Write>(out: &mut W, line: std::fmt::Arguments<'_>) -> Result<()> {
        out.write_fmt(line).map_err(|error| Fault::io(0, error))
    }
    match event {
        TextEvent::Catalog(catalog) => {
            for sensor in catalog.sensors() {
                push(out, format_args!("sensor {} {}\n", sensor.id, sensor.name))?;
            }
            for group in catalog.groups() {
                push(out, format_args!("group {} ", group.id))?;
                for (position, sensor) in group.sensors.iter().enumerate() {
                    if position != 0 {
                        push(out, format_args!(","))?;
                    }
                    push(out, format_args!("{sensor}"))?;
                }
                push(out, format_args!("\n"))?;
            }
        }
        TextEvent::Reference(reference) => {
            let key = reference.identity;
            if key.parent == 0 {
                push(
                    out,
                    format_args!(
                        "base {} {} {} {}\n",
                        key.id,
                        key.geometry.group,
                        key.geometry.ticks,
                        reference.mask.text()
                    ),
                )?;
            } else {
                push(
                    out,
                    format_args!(
                        "base {} {} {} {} {}\n",
                        key.id,
                        key.geometry.group,
                        key.geometry.ticks,
                        key.parent,
                        reference.mask.text()
                    ),
                )?;
            }
        }
        TextEvent::Batch(header, groups) => {
            push(
                out,
                format_args!(
                    "batch {} {} {} {}\n",
                    header.id,
                    header.grid.start(),
                    header.grid.step(),
                    header.grid.ticks()
                ),
            )?;
            for group in groups {
                push(out, format_args!("data {} ", group.group))?;
                match group.preference {
                    Preference::Auto => push(out, format_args!("auto"))?,
                    Preference::Packed => push(out, format_args!("raw"))?,
                    Preference::Runs => push(out, format_args!("rle"))?,
                    Preference::Baseline(id) => push(out, format_args!("ref:{id}"))?,
                }
                push(out, format_args!(" {} ", group.mask.text()))?;
                if group.values.is_empty() {
                    push(out, format_args!("-"))?;
                } else {
                    for (index, value) in group.values.iter().enumerate() {
                        if index != 0 {
                            push(out, format_args!(","))?;
                        }
                        push(out, format_args!("{value}"))?;
                    }
                }
                push(out, format_args!("\n"))?;
            }
            push(out, format_args!("end\n"))?;
        }
    }
    Ok(())
}
