//! `qjob cancel`.

use qjob_api::job::JobListQuery;
use qjob_client::Client;
use qjob_core::job::JobStatus;
use qjob_core::units::py_repr;

use super::{Failure, Outcome, api_message, block_on, client, println_out, println_styled};
use crate::cli::CancelArgs;
use crate::env::Env;
use crate::style;

/// Cancels the given jobs, or all of the user's queued and running jobs.
///
/// Every ID is looked up before anything is cancelled; one failure does not stop the others.
/// Who the user is, for `--all`, is the daemon's answer: `$USER` may name anyone.
pub fn run(args: &CancelArgs, env: &Env) -> Outcome {
    if args.all_jobs && !args.job_ids.is_empty() {
        return Err(Failure::Message(
            "--all cannot be combined with explicit job IDs.".into(),
        ));
    }
    if !args.all_jobs && args.job_ids.is_empty() {
        return Err(Failure::Message(
            "specify at least one JOB_ID or use --all.".into(),
        ));
    }
    let client = client(env)?;
    block_on(cancel(&client, args))?
}

/// The message for a daemon without `GET /auth/whoami`.
const NO_IDENTITY: &str = "The daemon cannot tell who you are, so --all is not safe: it is \
                           older than this qjob. Restart it, or name the job IDs.";

async fn cancel(client: &Client, args: &CancelArgs) -> Outcome {
    let ids = if args.all_jobs {
        let me = client
            .whoami()
            .await
            .map_err(Failure::msg)?
            .ok_or_else(|| Failure::Message(NO_IDENTITY.into()))?
            .username;
        let query = JobListQuery {
            user: Some(me.clone()),
            all_users: false,
            state: None,
            since: None,
            sort: "submitted".into(),
            limit: 1000,
            offset: 0,
        };
        let jobs = client.all_jobs(&query).await.map_err(Failure::msg)?;
        let ids: Vec<String> = jobs
            .into_iter()
            // An admin may cancel anyone's job, so what is cancelled is checked here too.
            .filter(|j| j.user == me)
            .filter(|j| matches!(j.status, JobStatus::Queued | JobStatus::Running))
            .map(|j| j.id)
            .collect();
        if ids.is_empty() {
            return println_out("No cancellable jobs found.");
        }
        ids
    } else {
        args.job_ids.clone()
    };

    let mut missing = false;
    for id in &ids {
        if client.job(id).await.map_err(Failure::msg)?.is_none() {
            style::error(format_args!("Job {} not found.", py_repr(id)));
            missing = true;
        }
    }
    if missing {
        return Err(Failure::Reported);
    }

    let mut failed = false;
    for id in &ids {
        match client.cancel(id).await {
            Ok(Some(job)) => println_styled(format_args!(
                "{} job {}",
                style::success("Cancelled"),
                job.id
            ))?,
            Ok(None) => {
                style::error(format_args!("Job {} not found.", py_repr(id)));
                failed = true;
            }
            Err(e) => {
                style::error(api_message(&e, &[403, 409]));
                failed = true;
            }
        }
    }
    if failed {
        Err(Failure::Reported)
    } else {
        Ok(())
    }
}
