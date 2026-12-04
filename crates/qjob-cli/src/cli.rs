//! Command-line syntax.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// A lightweight job scheduler designed for single-node lab-scale GPU servers.
#[derive(Debug, Parser)]
#[command(name = "qjob", version)]
pub struct Cli {
    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Commands that qjob runs itself.
    #[command(subcommand, hide = true)]
    Internal(Internal),
}

/// Commands that qjob runs itself.
#[derive(Debug, Subcommand)]
pub enum Internal {
    /// Run one job and record its result in the job directory.
    Supervise {
        /// The job's state directory, holding `spec.json`.
        job_dir: PathBuf,
    },
}
