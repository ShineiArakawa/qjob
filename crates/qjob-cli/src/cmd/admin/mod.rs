//! `qjob admin`.

pub mod account;
pub mod daemon;
pub mod list_jobs;
pub mod migrate;
pub mod resources;
pub mod service;
pub mod token;

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

use qjob_db::{SchemaStatus, describe_target, schema_status};
use sqlx::PgPool;

use super::{Failure, report};
use crate::cli::AdminCommand;
use crate::env::Env;

/// Runs an admin command and turns its outcome into the exit code.
pub fn run(command: AdminCommand, env: &Env) -> ExitCode {
    let outcome = match command {
        AdminCommand::Migrate(args) => migrate::run(&args, env),
        AdminCommand::CreateToken { username } => token::create(&username, env),
        AdminCommand::InitToken { username } => token::init(username.as_deref(), env),
        AdminCommand::SetResources(args) => resources::run(&args, env),
        AdminCommand::ListJobs { status } => list_jobs::run(status, env),
        AdminCommand::Daemon(args) => return daemon::run(&args, env),
        AdminCommand::Install(args) => service::install_command(args, env.explicit_file()),
        AdminCommand::Uninstall { yes } => service::uninstall_command(yes),
        AdminCommand::Up => service::up_command(),
        AdminCommand::Down { kill_jobs } => service::down_command(kill_jobs),
    };
    report(outcome)
}

/// The database URL from `QJOB_DB_URL`, in the process environment or the env file.
pub fn db_url(env: &Env) -> Result<String, Failure> {
    db_url_from(|name| env.get(name)).ok_or_else(|| Failure::Message(MISSING_DB_URL.into()))
}

/// The non-empty `QJOB_DB_URL` of `lookup`.
pub fn db_url_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    lookup("QJOB_DB_URL")
        .map(|v| v.to_string_lossy().into_owned())
        .filter(|v| !v.is_empty())
}

/// The message for a missing `QJOB_DB_URL`.
pub const MISSING_DB_URL: &str = "QJOB_DB_URL must be set to a PostgreSQL database URL. \
     Example: postgresql+psycopg://qjob:password@localhost:5432/qjob";

/// How long connecting to the database may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to the database; `Ok` holds the pool and the description of the target.
///
/// Neither the description nor any error mentions the password.
pub async fn connect(url: &str, pool_size: u32) -> Result<(PgPool, String), Failure> {
    let target = describe_target(url).map_err(Failure::msg)?;
    let cannot = |reason: &dyn std::fmt::Display| {
        Failure::Message(format!("Cannot connect to the database {target}: {reason}"))
    };
    let pool = tokio::time::timeout(CONNECT_TIMEOUT, qjob_db::connect(url, pool_size))
        .await
        .map_err(|_| cannot(&"timed out"))?
        .map_err(|e| cannot(&e))?;
    Ok((pool, target))
}

/// Fails with a hint unless the schema is the one this binary embeds.
pub async fn require_current_schema(pool: &PgPool, target: &str) -> Result<(), Failure> {
    match schema_status(pool).await.map_err(Failure::msg)? {
        SchemaStatus::Current => Ok(()),
        SchemaStatus::Pending(_) => Err(Failure::Message(format!(
            "The database schema of {target} is not up to date; run `qjob admin migrate`."
        ))),
        SchemaStatus::Unknown => Err(Failure::Message(format!(
            "The database schema of {target} is newer than this qjob; upgrade qjob."
        ))),
    }
}
