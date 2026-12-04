//! Commands that qjob runs itself.

use std::process::ExitCode;

use crate::cli::Internal;

/// Runs an internal command.
pub fn run(command: Internal) -> ExitCode {
    match command {
        Internal::Supervise { job_dir } => qjob_supervisor::run(&job_dir),
    }
}
