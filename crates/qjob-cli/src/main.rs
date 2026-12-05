//! The qjob command line interface.

mod cli;
mod cmd;
mod env;
mod table;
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
        other => other,
    };
    match Env::load(&cli.env_file) {
        Ok(env) => cmd::run(command, &env),
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}
