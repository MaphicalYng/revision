//! `revision` — public CLI.
//!
//! Exit codes: 0 for a clean run, help or version; 1 for a startup/listener
//! failure; 2 for argument errors (with the reference's two-line message).

use std::process::ExitCode;

use revision_cli::args::{self, Parsed};
use revision_cli::serve;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match args::parse(&argv) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("revision: {}", error.message);
            eprintln!("try \"revision --help\"");
            return ExitCode::from(2);
        }
    };

    match parsed {
        Parsed::Help => {
            println!("{}", args::usage());
            ExitCode::SUCCESS
        }
        Parsed::Version => {
            println!("{}", args::version());
            ExitCode::SUCCESS
        }
        Parsed::Run(options) => match serve::run_public(options) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("revision: {message}");
                ExitCode::from(1)
            }
        },
    }
}
