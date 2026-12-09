//! The qjob command line interface.

mod cli;
mod cmd;
mod dashboard;
mod env;
mod grid;
mod style;
mod table;
mod timearg;
mod units;
mod volatile;

use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use qjob_daemon::EXIT_CONFIG;

use crate::cli::{AdminCommand, Cli, Command};
use crate::env::Env;

fn main() -> ExitCode {
    // First, before anything is printed: a Tab in the shell runs qjob with QJOB_COMPLETE set.
    cmd::completions::answer();
    let cli = Cli::parse();
    // Internal commands run before anything else: no env file, no runtime, no threads.
    let command = match cli.command {
        Command::Internal(command) => return cmd::internal::run(command),
        // The script needs no settings, so a broken env file must not get in the way.
        Command::Completions { shell } => return cmd::report(cmd::completions::run(shell)),
        other => other,
    };
    let env = if let Some(path) = &cli.env_file {
        match Env::load(path) {
            Ok(env) => env,
            Err(message) => {
                style::error(message);
                // A daemon that systemd restarted would only fail again.
                return match command {
                    Command::Admin(AdminCommand::Daemon(_)) => ExitCode::from(EXIT_CONFIG),
                    _ => ExitCode::FAILURE,
                };
            }
        }
    } else {
        let (env, warnings) = Env::load_default(Path::new(".env"));
        for warning in warnings {
            style::warning(format_args!("{warning}."));
        }
        env
    };
    cmd::run(command, &env.with_explicit_file(cli.env_file))
}
