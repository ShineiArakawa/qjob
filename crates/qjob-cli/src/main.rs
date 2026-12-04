//! The qjob command line interface.

mod cli;
mod cmd {
    pub mod internal;
}

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Internal(command) => cmd::internal::run(command),
    }
}
