//! Commands that qjob runs itself.

use std::process::ExitCode;

use crate::cli::InternalCommand;

/// Runs an internal command.
pub fn run(command: InternalCommand) -> ExitCode {
    match command {
        InternalCommand::Supervise { job_dir } => qjob_supervisor::run(&job_dir),
        InternalCommand::Hold => qjob_daemon::hold(),
        InternalCommand::Inspect { script, workdir } => {
            qjob_daemon::inspect::run(&script, workdir.as_deref())
        }
    }
}
