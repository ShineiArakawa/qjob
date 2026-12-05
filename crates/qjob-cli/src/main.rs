//! The qjob command line interface.

mod cli;
mod cmd;
mod dashboard;
mod env;
mod table;
mod units;
mod volatile;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};
use crate::env::Env;

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Internal commands run before anything else: no env file, no runtime, no threads.
    let command = match cli.command {
        Command::Internal(command) => return cmd::internal::run(command),
        // The script needs no settings, so a broken env file must not get in the way.
        Command::Completions { shell } => return cmd::report(cmd::completions::run(shell)),
        other => other,
    };
    let path = cli.env_file.clone().unwrap_or_else(|| ".env".into());
    match Env::load(&path) {
        Ok(env) => cmd::run(command, &env.with_explicit_file(cli.env_file)),
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}
