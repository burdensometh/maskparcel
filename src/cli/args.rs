use maskparcel::bits::{ cap, Code, Fault, Limits, Result };
use maskparcel::index::{ QueryOptions, Selection };
use maskparcel::parcel::Window;
use maskparcel::verify::SlotOrder;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::str::FromStr;

pub const HELP: &str =
    "\
MaskParcel archive engine

  maskparcel [limits] pack INPUT OUTPUT
  maskparcel [limits] unpack ARCHIVE OUTPUT [--flatten]
  maskparcel [limits] reindex ARCHIVE OUTPUT
  maskparcel [limits] check ARCHIVE [--details N]
  maskparcel [limits] manifest ARCHIVE [--entries]
  maskparcel [limits] footprint ARCHIVE
  maskparcel [limits] group ARCHIVE BATCH GROUP
  maskparcel [limits] dependencies ARCHIVE [--baseline ID]
  maskparcel [limits] query ARCHIVE FROM UNTIL [--sensors ID,ID] [--present] [--rows N]
  maskparcel [limits] plan ARCHIVE FROM UNTIL [--sensors ID,ID] [--rows N]
  maskparcel [limits] coverage ARCHIVE FROM UNTIL [--sensors ID,ID] [--rows N]
  maskparcel [limits] slice ARCHIVE OUTPUT FROM UNTIL [--sensors ID,ID] [--rows N]
  maskparcel [limits] compare LEFT RIGHT [--details N]
  maskparcel [limits] migrate ARCHIVE OUTPUT --order-file SLOTS.txt
  maskparcel [limits] migrate ARCHIVE OUTPUT --order 'group GROUP S,S,...'
  maskparcel [limits] migrate ARCHIVE SLOTS.txt OUTPUT

The migrate order file uses `group NUMBER SENSOR,SENSOR` lines in target slot
order (compact `N=S,S` lines and `;`-separated statements are accepted).
The same operation is available as `reorder` and `reslot`.
Input '-' reads text from standard input for pack.
Output '-' writes unpacked text to standard output for unpack.
Time bounds are signed integer ticks in a half-open interval.
Limit flags precede the command: --archive-bytes --frame-bytes --frames
  --cells --ticks --sensors --groups --baselines --batches --entries --max-rows --work-cells.
See FORMAT.md for the wire format and README.md for the import grammar.
";

pub struct Options {
    pub command: Command,
    pub limits: Limits,
}

pub enum Command {
    Help,
    Version,
    Pack {
        input: String,
        output: String,
    },
    Unpack {
        input: String,
        output: String,
        keep: bool,
    },
    Reindex {
        input: String,
        output: String,
    },
    Check {
        input: String,
        details: usize,
    },
    Footprint {
        input: String,
    },
    Manifest {
        input: String,
        entries: bool,
    },
    Group {
        input: String,
        batch: u32,
        group: u16,
    },
    Dependencies {
        input: String,
        id: Option<u32>,
    },
    Query {
        input: String,
        query: QueryOptions,
    },
    Plan {
        input: String,
        query: QueryOptions,
    },
    Coverage {
        input: String,
        query: QueryOptions,
    },
    Slice {
        input: String,
        output: String,
        query: QueryOptions,
    },
    Compare {
        left: String,
        right: String,
        details: usize,
    },
    Migrate {
        input: String,
        output: String,
        order: MigrateOrder,
    },
}

/// How the target slot order was supplied to `migrate`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MigrateOrder {
    /// Inline specification text (from `--order`).
    Text(String),
    /// Path to an order specification file (from `--order-file`).
    File(String),
    /// A positional token that is either a spec file path or inline text.
    Positional(String),
}

struct Args<'a> {
    rest: &'a [String],
}

fn invalid(detail: impl Into<String>) -> Fault {
    Fault::new(Code::Input, 0, detail)
}

impl<'a> Args<'a> {
    fn next(&mut self, field: &str) -> Result<&'a str> {
        let (head, rest) = self.rest
            .split_first()
            .ok_or_else(|| invalid(format!("missing {field}")))?;
        self.rest = rest;
        Ok(head)
    }

    fn word(&mut self, field: &str) -> Result<String> {
        self.next(field).map(str::to_owned)
    }

    fn number<T: FromStr>(&mut self, field: &str) -> Result<T> {
        let value = self.next(field)?;
        value.parse().map_err(|_| invalid(format!("{field} has invalid value {value}")))
    }

    fn peek(&self) -> Option<&str> {
        self.rest.first().map(String::as_str)
    }

    fn take_flag(&mut self, flag: &str) -> bool {
        if self.peek() == Some(flag) {
            self.rest = &self.rest[1..];
            true
        } else {
            false
        }
    }

    fn finish(&self) -> Result<()> {
        match self.peek() {
            None => Ok(()),
            Some(field) => Err(invalid(format!("unexpected argument {field}"))),
        }
    }
}

pub fn parse(values: &[String]) -> Result<Options> {
    let mut args = Args { rest: values };
    let mut limits = Limits::default();
    let mut seen = BTreeSet::new();
    while let Some(flag) = args.peek().filter(|flag| flag.starts_with("--")) {
        if matches!(flag, "--help" | "--version") {
            break;
        }
        let flag = args.next("limit flag")?;
        if !seen.insert(flag) {
            return Err(invalid(format!("limit {flag} was provided twice")));
        }
        match flag {
            "--archive-bytes" => {
                limits.archive_bytes = args.number(flag)?;
            }
            "--frame-bytes" => {
                limits.frame_bytes = args.number(flag)?;
            }
            "--frames" => {
                limits.frame_count = args.number(flag)?;
            }
            "--cells" => {
                limits.cells = args.number(flag)?;
            }
            "--ticks" => {
                limits.ticks = args.number(flag)?;
            }
            "--sensors" => {
                limits.sensors = args.number(flag)?;
            }
            "--groups" => {
                limits.groups = args.number(flag)?;
            }
            "--baselines" => {
                limits.baselines = args.number(flag)?;
            }
            "--batches" => {
                limits.batches = args.number(flag)?;
            }
            "--entries" => {
                limits.directory_entries = args.number(flag)?;
            }
            "--max-rows" => {
                limits.rows = args.number(flag)?;
            }
            "--work-cells" => {
                limits.work_cells = args.number(flag)?;
            }
            _ => {
                return Err(invalid(format!("unknown global limit {flag}")));
            }
        }
    }
    validate_limits(&limits)?;
    let Some(_) = args.peek() else {
        return Ok(Options { command: Command::Help, limits });
    };
    let operation = args.next("command")?;
    let command = match operation {
        "help" | "--help" | "-h" => Command::Help,
        "version" | "--version" | "-V" => Command::Version,
        "pack" =>
            Command::Pack {
                input: args.word("text input")?,
                output: archive_path(&mut args, "archive output")?,
            },
        "unpack" =>
            Command::Unpack {
                input: archive_path(&mut args, "archive input")?,
                output: args.word("text output")?,
                keep: !args.take_flag("--flatten"),
            },
        "reindex" =>
            Command::Reindex {
                input: archive_path(&mut args, "archive input")?,
                output: archive_path(&mut args, "archive output")?,
            },
        "check" =>
            Command::Check {
                input: archive_path(&mut args, "archive input")?,
                details: detail_count(&mut args, &limits)?,
            },
        "footprint" =>
            Command::Footprint {
                input: archive_path(&mut args, "archive input")?,
            },
        "manifest" =>
            Command::Manifest {
                input: archive_path(&mut args, "archive input")?,
                entries: args.take_flag("--entries"),
            },
        "group" =>
            Command::Group {
                input: archive_path(&mut args, "archive input")?,
                batch: args.number("batch number")?,
                group: args.number("group number")?,
            },
        "dependencies" =>
            Command::Dependencies {
                input: archive_path(&mut args, "archive input")?,
                id: if args.take_flag("--baseline") {
                    Some(args.number("baseline number")?)
                } else {
                    None
                },
            },
        "query" | "plan" | "coverage" => {
            let input = archive_path(&mut args, "archive input")?;
            let query = query_options(&mut args, &limits, operation == "query")?;
            match operation {
                "query" => Command::Query { input, query },
                "plan" => Command::Plan { input, query },
                _ => Command::Coverage { input, query },
            }
        }
        "slice" =>
            Command::Slice {
                input: archive_path(&mut args, "archive input")?,
                output: archive_path(&mut args, "archive output")?,
                query: query_options(&mut args, &limits, false)?,
            },
        "compare" =>
            Command::Compare {
                left: archive_path(&mut args, "left archive")?,
                right: archive_path(&mut args, "right archive")?,
                details: detail_count(&mut args, &limits)?,
            },
        "migrate" | "reorder" | "reslot" | "relayout" | "reorder-slots" | "slot-reorder" |
        "migrate-slots" => parse_migrate(&mut args)?,
        other => {
            return Err(invalid(format!("unknown command {other}")));
        }
    };
    args.finish()?;
    Ok(Options { command, limits })
}

fn archive_path(args: &mut Args<'_>, field: &str) -> Result<String> {
    let value = args.word(field)?;
    if value == "-" {
        return Err(invalid(format!("{field} requires a seekable file path")));
    }
    Ok(value)
}

fn query_options(
    args: &mut Args<'_>,
    limits: &Limits,
    accepts_present: bool
) -> Result<QueryOptions> {
    let from = args.number("window start")?;
    let until = args.number("window end")?;
    let mut selected = Selection::All;
    let mut rows = limits.rows;
    let mut only_present = false;
    let mut seen = BTreeSet::new();
    while args.peek().is_some() {
        let option = args.next("query option")?;
        if !seen.insert(option) {
            return Err(invalid(format!("option {option} was provided twice")));
        }
        match option {
            "--sensors" => {
                let value = args.next("sensor projection")?;
                let mut numbers = BTreeSet::new();
                let mut count = 0;
                for id in value.split(',') {
                    count += 1;
                    cap(count, limits.sensors, 0, "sensor projection entries")?;
                    let id = id
                        .parse::<u16>()
                        .map_err(|_| invalid(format!("invalid sensor number {id}")))?;
                    numbers.insert(id);
                }
                selected = Selection::Sensors(numbers.into_iter().collect());
            }
            "--rows" => {
                rows = args.number("row limit")?;
            }
            "--present" if accepts_present => {
                only_present = true;
            }
            _ => {
                return Err(invalid(format!("unexpected query option {option}")));
            }
        }
    }
    cap(rows, limits.rows, 0, "row limit")?;
    Ok(QueryOptions {
        window: Window::new(from, until)?,
        sensors: selected,
        only_present,
        row_limit: rows,
    })
}

fn detail_count(args: &mut Args<'_>, limits: &Limits) -> Result<usize> {
    let count = if args.take_flag("--details") {
        args.number("detail count")?
    } else {
        (100).min(limits.rows)
    };
    cap(count, limits.rows, 0, "detail count")?;
    Ok(count)
}

fn parse_migrate(args: &mut Args<'_>) -> Result<Command> {
    let mut positionals = Vec::new();
    let mut text_order: Option<String> = None;
    let mut file_order: Option<String> = None;
    while args.peek().is_some() {
        let token = args.next("migrate argument")?;
        match token {
            "--order" | "--order-text" | "--slots" | "--slot-order" | "--order-spec" | "--spec" => {
                let value = args.next("slot order specification")?;
                if text_order.is_some() {
                    return Err(invalid("slot order text was provided twice"));
                }
                text_order = Some(value.to_owned());
            }
            "--order-file" | "--slots-file" | "--slot-order-file" | "--spec-file" => {
                let value = args.next("slot order file")?;
                if file_order.is_some() {
                    return Err(invalid("slot order file was provided twice"));
                }
                file_order = Some(value.to_owned());
            }
            other if other.starts_with("--") => {
                return Err(invalid(format!("unexpected migrate option {other}")));
            }
            other => positionals.push(other.to_owned()),
        }
    }
    if positionals.is_empty() {
        return Err(invalid("migrate requires ARCHIVE OUTPUT and a slot order"));
    }
    let input = positionals[0].clone();
    if input == "-" {
        return Err(invalid("archive input requires a seekable file path"));
    }
    let rest = &positionals[1..];
    let (output, positional_spec) = match rest.len() {
        0 => {
            return Err(invalid(
                "migrate requires an output archive and a slot order (use --order-file SLOTS.txt or --order TEXT)",
            ));
        }
        1 => {
            if text_order.is_some() || file_order.is_some() {
                (rest[0].clone(), None)
            } else {
                return Err(invalid(
                    "migrate needs an output archive; use `migrate ARCHIVE OUTPUT --order-file SLOTS.txt` \
                     or `migrate ARCHIVE SLOTS.txt OUTPUT`",
                ));
            }
        }
        2 => classify_output_and_spec(&rest[0], &rest[1])?,
        _ => return Err(invalid("migrate takes ARCHIVE OUTPUT and one slot order")),
    };
    let order = match (text_order, file_order, positional_spec) {
        (Some(text), None, None) => MigrateOrder::Text(text),
        (None, Some(file), None) => MigrateOrder::File(file),
        (None, None, Some(spec)) => MigrateOrder::Positional(spec),
        _ => {
            return Err(invalid(
                "provide exactly one slot order: --order TEXT, --order-file PATH, or a positional order file",
            ));
        }
    };
    Ok(Command::Migrate { input, output, order })
}

/// With three positional arguments `ARCHIVE A B`, decide which of `A`/`B` is
/// the output archive and which is the slot-order specification.  Explicit
/// flags are the unambiguous path; this heuristic keeps the two natural
/// positional orders (`ARCHIVE ORDER OUTPUT` and `ARCHIVE OUTPUT ORDER`)
/// working for probes and interactive use.
fn classify_output_and_spec(x: &str, y: &str) -> Result<(String, Option<String>)> {
    let x_archive = is_archive_file(x);
    let y_archive = is_archive_file(y);
    if x_archive && !y_archive {
        return Ok((x.to_owned(), Some(y.to_owned())));
    }
    if y_archive && !x_archive {
        return Ok((y.to_owned(), Some(x.to_owned())));
    }
    let x_spec = token_is_order_spec(x);
    let y_spec = token_is_order_spec(y);
    match (x_spec, y_spec) {
        (true, false) => Ok((y.to_owned(), Some(x.to_owned()))),
        (false, true) => Ok((x.to_owned(), Some(y.to_owned()))),
        (true, true) => {
            if output_name_looks_like_archive(y) {
                Ok((y.to_owned(), Some(x.to_owned())))
            } else {
                Ok((x.to_owned(), Some(y.to_owned())))
            }
        }
        (false, false) => {
            if output_name_looks_like_archive(x) {
                Ok((x.to_owned(), Some(y.to_owned())))
            } else if output_name_looks_like_archive(y) {
                Ok((y.to_owned(), Some(x.to_owned())))
            } else {
                Err(invalid(format!(
                    "cannot tell output archive from slot order between {x} and {y}; use --order-file"
                )))
            }
        }
    }
}

fn is_archive_file(path: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0_u8; 8];
    file.read_exact(&mut magic).is_ok() && magic == *b"MPARCEL1"
}

fn token_is_order_spec(token: &str) -> bool {
    if SlotOrder::parse(token, &Limits::default()).is_ok() {
        return true;
    }
    if let Ok(metadata) = std::fs::metadata(token) {
        if metadata.is_file() {
            if let Ok(content) = std::fs::read_to_string(token) {
                if SlotOrder::parse(&content, &Limits::default()).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

fn output_name_looks_like_archive(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.ends_with(".mpa") || lower.ends_with(".mparcel") || lower.ends_with(".mp")
}

fn validate_limits(limits: &Limits) -> Result<()> {
    let ceilings = Limits::default();
    if limits.work_cells > ceilings.work_cells {
        return Err(invalid("decode work cell limit can only be lowered"));
    }
    if limits.archive_bytes > ceilings.archive_bytes {
        return Err(invalid("archive byte limit can only be lowered"));
    }
    for (name, value, ceiling) in [
        ("frame bytes", limits.frame_bytes, ceilings.frame_bytes),
        ("frames", limits.frame_count, ceilings.frame_count),
        ("cells", limits.cells, ceilings.cells),
        ("ticks", limits.ticks, ceilings.ticks),
        ("sensors", limits.sensors, ceilings.sensors),
        ("groups", limits.groups, ceilings.groups),
        ("baselines", limits.baselines, ceilings.baselines),
        ("batches", limits.batches, ceilings.batches),
        ("directory entries", limits.directory_entries, ceilings.directory_entries),
        ("rows", limits.rows, ceilings.rows),
    ] {
        if value > ceiling {
            return Err(invalid(format!("{name} limit {value} exceeds {ceiling}")));
        }
    }
    Ok(())
}
