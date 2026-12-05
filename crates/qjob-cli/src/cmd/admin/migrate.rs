//! `qjob admin migrate`.

use std::io::{self, BufRead};

use qjob_db::{
    SchedulerLock, SchemaStatus, can_create_schema, legacy_tables_present, migrate, schema_status,
};
use sqlx::PgPool;

use super::super::{Failure, Outcome, block_on, print_out, println_out, println_styled};
use super::{connect, db_url};
use crate::cli::MigrateArgs;
use crate::env::Env;
use crate::style;

/// Reports on the migrations (`--check`) or applies them, following design §8.2.
pub fn run(args: &MigrateArgs, env: &Env) -> Outcome {
    let url = db_url(env)?;
    block_on(migrate_database(&url, args))?
}

async fn migrate_database(url: &str, args: &MigrateArgs) -> Outcome {
    let (pool, target) = connect(url, 2).await?;
    println_out(&format!("Database: {target}"))?;
    let status = schema_status(&pool).await.map_err(Failure::msg)?;
    let pending = match status {
        SchemaStatus::Unknown => {
            return Err(Failure::Message(format!(
                "The database schema is newer than this qjob ({}); upgrade qjob, as \
                 `qjob admin migrate` does not downgrade.",
                env!("CARGO_PKG_VERSION")
            )));
        }
        SchemaStatus::Current => Vec::new(),
        SchemaStatus::Pending(pending) => pending,
    };
    let allowed = can_create_schema(&pool).await.map_err(Failure::msg)?;
    println_out(&format!(
        "CREATE privilege: {}",
        if allowed { "yes" } else { "no" }
    ))?;
    if pending.is_empty() {
        println_out("The schema is up to date.")?;
    } else {
        println_out(&format!("Pending migrations ({}):", pending.len()))?;
        for description in &pending {
            println_out(&format!("  - {description}"))?;
        }
        if !allowed {
            return Err(Failure::Message(grant_hint(&pool).await?));
        }
    }
    if args.check {
        return Ok(());
    }

    if !pending.is_empty() {
        if !args.yes && !confirmed()? {
            return Err(Failure::Message("Aborted. Nothing was changed.".into()));
        }
        apply(url, &pool).await?;
        println_styled(format_args!(
            "{} {} migration(s).",
            style::success("Applied"),
            pending.len()
        ))?;
    }
    if legacy_tables_present(&pool).await.map_err(Failure::msg)? {
        println_out(
            "The tables of the Python version in the public schema were left untouched; \
             drop them when they are no longer needed.",
        )?;
    }
    Ok(())
}

/// Asks on stdout and reads the answer from stdin; only `y` or `yes` is a yes.
fn confirmed() -> Result<bool, Failure> {
    print_out("Apply these migrations? [y/N] ")?;
    let mut answer = String::new();
    io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(Failure::msg)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Applies the migrations while holding the scheduler's lock.
async fn apply(url: &str, pool: &PgPool) -> Outcome {
    let lock = SchedulerLock::try_acquire(url)
        .await
        .map_err(Failure::msg)?
        .ok_or_else(|| {
            Failure::Message(
                "A qjob scheduler is running (it holds the scheduler lock); stop it and try \
                 again."
                    .into(),
            )
        })?;
    let applied = migrate(pool).await.map_err(Failure::msg);
    let released = lock.release().await.map_err(Failure::msg);
    applied.and(released)
}

/// The message for a role that may not create the schema, with the statement that fixes it.
async fn grant_hint(pool: &PgPool) -> Result<String, Failure> {
    let statement: String = sqlx::query_scalar(
        "SELECT format('GRANT CREATE ON DATABASE %I TO %I;', current_database(), current_user)",
    )
    .fetch_one(pool)
    .await
    .map_err(Failure::msg)?;
    Ok(format!(
        "The database role may not create the qjob schema. As a database administrator, run: \
         {statement}"
    ))
}
