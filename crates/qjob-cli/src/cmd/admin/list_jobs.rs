//! `qjob admin list-jobs`.

use qjob_api::job::JobListQuery;

use super::super::{Failure, Outcome, api_message, block_on, client, println_out, println_styled};
use crate::env::Env;
use crate::table::{Screen, job_table};

/// Lists the jobs of all users, optionally in one state.
pub fn run(status: Option<String>, env: &Env) -> Outcome {
    let client = client(env)?;
    let query = JobListQuery {
        user: None,
        all_users: true,
        state: status,
        since: None,
        sort: "submitted".into(),
        limit: 0,
        offset: 0,
    };
    let jobs = block_on(client.all_jobs(&query))?
        .map_err(|e| Failure::Message(api_message(&e, &[400])))?;
    if jobs.is_empty() {
        return println_out("No jobs found.");
    }
    println_styled(job_table(&jobs, true, &Screen::detect()))
}
