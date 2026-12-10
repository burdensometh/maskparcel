use maskparcel::bits::{ Fault, Result };
use maskparcel::index::{ Finding, Location, Row };
use maskparcel::mask::{ Quality, Tally };
use maskparcel::verify::Difference;
use std::fmt::{ Arguments, Display };
use std::io::Write;

pub fn line(output: &mut impl Write, args: Arguments<'_>) -> Result<()> {
    output.write_fmt(args).map_err(|error| Fault::io(0, error))?;
    output.write_all(b"\n").map_err(|error| Fault::io(0, error))
}

pub fn safe(input: &str) -> String {
    input
        .chars()
        .flat_map(|c| {
            match c {
                '\t' => vec!['\\', 't'],
                '\n' => vec!['\\', 'n'],
                '\r' => vec!['\\', 'r'],
                '\\' => vec!['\\', '\\'],
                c if c.is_control() => c.escape_default().collect(),
                c => vec![c],
            }
        })
        .collect()
}

pub fn maybe<T: Display>(value: Option<T>) -> String {
    value.map_or_else(
        || "-".to_owned(),
        |value| value.to_string()
    )
}

pub fn tally(tally: Tally) -> [usize; 4] {
    Quality::ALL.map(|state| tally.get(state))
}

pub fn finding(out: &mut impl Write, finding: &Finding) -> Result<()> {
    let location = match finding.location {
        Location::Archive => "archive".to_owned(),
        Location::Directory => "directory".to_owned(),
        Location::Entry(batch, group, index, offset) => {
            format!("entry:{batch}:{group}:{index}:{offset}")
        }
        Location::Frame(sequence) => format!("frame:{sequence}"),
        Location::Baseline(id) => format!("baseline:{id}"),
        Location::Batch(id) => format!("batch:{id}"),
        Location::Group(batch, group, reference) => {
            format!("group:{batch}:{group}:{}", maybe(reference))
        }
    };
    line(
        out,
        format_args!(
            "issue\t{}\t{}\t{}\t{}",
            location,
            finding.fault.code.token(),
            finding.fault.offset,
            safe(&finding.fault.detail)
        )
    )
}

pub fn row(out: &mut impl Write, row: Row) -> Result<()> {
    line(
        out,
        format_args!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            row.time,
            row.batch,
            row.group,
            row.sensor,
            row.quality.label(),
            maybe(row.value)
        )
    )
}

pub fn difference(out: &mut impl Write, event: &Difference) -> Result<()> {
    line(
        out,
        format_args!(
            "difference\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            event.kind.label(),
            maybe(event.batch),
            maybe(event.group),
            maybe(event.tick),
            maybe(event.sensor),
            safe(&event.left),
            safe(&event.right)
        )
    )
}
