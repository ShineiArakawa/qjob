//! Command-line syntax.
//!
//! Help texts are explicit attributes: clap would strip the final period of a doc comment.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// Jobs listed by `status` when `--limit` is not given.
pub const DEFAULT_STATUS_LIMIT: i64 = 20;
/// Largest `--limit` accepted by `status`.
pub const MAX_STATUS_LIMIT: i64 = 1000;

/// A lightweight job scheduler designed for single-node lab-scale GPU servers.
#[derive(Debug, Parser)]
#[command(
    name = "qjob",
    version,
    arg_required_else_help = true,
    about = "A lightweight job scheduler designed for single-node lab-scale GPU servers."
)]
pub struct Cli {
    /// Environment file; settings it gives never override the process environment.
    #[arg(
        long,
        global = true,
        default_value = ".env",
        help = "Path to .env file (loaded if it exists)."
    )]
    pub env_file: PathBuf,
    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Submit a shell script to the job queue.
    #[command(
        about = "Submit a shell script to the job queue.",
        long_about = "Submit a shell script to the job queue.\n\n\
                      The script may contain #QJOB directives in its leading comment block.\n\
                      Options given on the command line override the corresponding directives."
    )]
    Submit(SubmitArgs),
    /// Show job status.
    #[command(
        about = "Show job status.",
        long_about = "Show job status.\n\nWithout arguments, lists jobs submitted by the current user."
    )]
    Status(StatusArgs),
    /// Cancel one or more queued or running jobs.
    #[command(about = "Cancel one or more queued or running jobs.")]
    Cancel(CancelArgs),
    /// Print the stdout (or stderr) log of a job.
    #[command(about = "Print the stdout (or stderr) log of a job.")]
    Log(LogArgs),
    /// Show current resource availability.
    #[command(about = "Show current resource availability.")]
    Resources,
    /// Open the live TUI dashboard.
    #[command(about = "Open the live TUI dashboard showing job status and resource usage.")]
    Dash(DashArgs),
    /// Print a shell completion script.
    #[command(about = "Print a shell completion script.")]
    Completions {
        /// Shell to generate the script for.
        #[arg(help = "Shell to generate the script for.")]
        shell: clap_complete::Shell,
    },
    /// Administrative commands.
    #[command(subcommand, about = "Administrative commands.")]
    Admin(AdminCommand),
    /// Commands that qjob runs itself.
    #[command(subcommand, hide = true)]
    Internal(InternalCommand),
}

/// Arguments of `qjob submit`.
#[derive(Debug, Args)]
pub struct SubmitArgs {
    /// Script to submit.
    #[arg(value_name = "SCRIPT", help = "Path to the shell script to submit.")]
    pub script: String,
    /// `--name` override.
    #[arg(long, allow_hyphen_values = true, help = "Job name.")]
    pub name: Option<String>,
    /// `--cpus` override.
    #[arg(long, allow_hyphen_values = true, help = "Number of CPU cores.")]
    pub cpus: Option<String>,
    /// `--gpus` override.
    #[arg(long, allow_hyphen_values = true, help = "Number of GPUs.")]
    pub gpus: Option<String>,
    /// `--mem` override.
    #[arg(long, allow_hyphen_values = true, help = "Memory, e.g. 16G or 512M.")]
    pub mem: Option<String>,
    /// `--walltime` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Walltime as HH:MM:SS or MM:SS."
    )]
    pub walltime: Option<String>,
    /// `--priority` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "low, normal, high, or 0\u{2013}100."
    )]
    pub priority: Option<String>,
    /// `--env` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Comma-separated environment variable names."
    )]
    pub env: Option<String>,
}

/// Arguments of `qjob status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Job to inspect.
    #[arg(
        value_name = "JOB_ID",
        help = "Job ID to inspect. Omit to list all jobs."
    )]
    pub job_id: Option<String>,
    /// Only this user's jobs.
    #[arg(short, long, allow_hyphen_values = true, help = "Filter by username.")]
    pub user: Option<String>,
    /// No limit on the number of jobs.
    #[arg(
        short = 'a',
        long = "all",
        help = "Show all matching jobs instead of the latest 20."
    )]
    pub show_all: bool,
    /// Jobs of every user.
    #[arg(long, help = "Show jobs from all users instead of the current user.")]
    pub all_users: bool,
    /// Number of jobs to show.
    #[arg(
        short = 'n',
        long,
        allow_negative_numbers = true,
        help = "Show the latest N matching jobs. Defaults to 20."
    )]
    pub limit: Option<i64>,
    /// Comma-separated states.
    #[arg(
        short = 's',
        long = "state",
        allow_hyphen_values = true,
        value_name = "STATE_FILTER",
        help = "Filter by state. Comma-separated values are accepted."
    )]
    pub state_filter: Option<String>,
    /// Lower bound of the submission time.
    #[arg(
        long = "since",
        allow_hyphen_values = true,
        value_name = "SINCE_FILTER",
        help = "Show jobs submitted since a duration or ISO date/time, e.g. 24h or 2026-05-01."
    )]
    pub since_filter: Option<String>,
    /// Sort key.
    #[arg(
        long = "sort",
        allow_hyphen_values = true,
        value_name = "SORT_KEY",
        default_value = "submitted",
        help = "Sort by submitted, started, finished, priority, or user."
    )]
    pub sort_key: String,
}

/// Arguments of `qjob cancel`.
#[derive(Debug, Args)]
pub struct CancelArgs {
    /// Jobs to cancel.
    #[arg(value_name = "JOB_IDS", help = "IDs of the jobs to cancel.")]
    pub job_ids: Vec<String>,
    /// Cancel every queued and running job of the current user.
    #[arg(
        short = 'a',
        long = "all",
        help = "Cancel all your queued and running jobs."
    )]
    pub all_jobs: bool,
}

/// Arguments of `qjob log`.
#[derive(Debug, Args)]
pub struct LogArgs {
    /// Job whose log to print.
    #[arg(value_name = "JOB_ID", help = "ID of the job whose log to display.")]
    pub job_id: String,
    /// Print stderr instead of stdout.
    #[arg(short = 'e', long, help = "Show stderr instead of stdout.")]
    pub stderr: bool,
}

/// Arguments of `qjob dash`.
#[derive(Debug, Args)]
pub struct DashArgs {
    /// Seconds between refreshes.
    #[arg(
        short,
        long,
        default_value_t = 2.0,
        help = "Seconds between screen refreshes."
    )]
    pub refresh: f64,
}

/// Administrative commands; the real set arrives with the admin task.
#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Any subcommand; not implemented yet.
    #[command(external_subcommand)]
    Unimplemented(Vec<OsString>),
}

/// Commands that qjob runs itself.
#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run one job and record its result in the job directory.
    Supervise {
        /// The job's state directory, holding `spec.json`.
        job_dir: PathBuf,
    },
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn internal_is_hidden() {
        let internal = Cli::command()
            .find_subcommand("internal")
            .expect("internal exists")
            .is_hide_set();
        assert!(internal);
    }
}
