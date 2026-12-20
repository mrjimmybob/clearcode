use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    match clearcode::cli::run(clearcode::cli::Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(1)
        }
    }
}
