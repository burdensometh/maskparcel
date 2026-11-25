#![forbid(unsafe_code)]

#[path = "cli/mod.rs"]
mod cli;

use maskparcel::bits::{ Code, Fault };
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Result<Vec<_>, _> = std::env
        ::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string().map_err(|_|
                Fault::new(Code::Input, 0, "command arguments must be UTF-8")
            )
        })
        .collect();
    let result = args.and_then(cli::run);
    match result {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(if error.code == Code::Input { 64 } else { 2 })
        }
    }
}
