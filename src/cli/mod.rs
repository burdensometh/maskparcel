mod args;
mod display;
mod ops;

use args::{ Command, Options };
use maskparcel::bits::Result;

pub fn run(values: Vec<String>) -> Result<u8> {
    let Options { command, limits } = args::parse(&values)?;
    match command {
        Command::Help => {
            print!("{}", args::HELP);
            Ok(0)
        }
        Command::Version => {
            println!("maskparcel {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Command::Pack { input, output } => ops::pack(&input, &output, &limits),
        Command::Unpack { input, output, keep } => ops::unpack(&input, &output, keep, &limits),
        Command::Reindex { input, output } => ops::reindex(&input, &output, &limits),
        Command::Check { input, details } => ops::check(&input, details, &limits),
        Command::Footprint { input } => ops::footprint(&input, &limits),
        Command::Manifest { input, entries } => ops::manifest(&input, entries, &limits),
        Command::Group { input, batch, group } => ops::group(&input, batch, group, &limits),
        Command::Dependencies { input, id } => ops::dependencies(&input, id, &limits),
        Command::Query { input, query } => ops::query(&input, query, &limits),
        Command::Plan { input, query } => ops::plan(&input, query, &limits),
        Command::Coverage { input, query } => ops::coverage(&input, query, &limits),
        Command::Slice { input, output, query } => ops::slice(&input, &output, query, &limits),
        Command::Compare { left, right, details } => ops::compare(&left, &right, details, &limits),
        Command::Migrate { input, output, order } => ops::migrate(&input, &output, order, &limits),
    }
}
