//! `qjob log`.

use super::{Failure, Outcome, api_message, block_on, client, print_out};
use crate::cli::LogArgs;
use crate::env::Env;

/// Prints the stdout or stderr log of a job as the server returns it.
pub fn run(args: &LogArgs, env: &Env) -> Outcome {
    let stream = if args.stderr { "stderr" } else { "stdout" };
    let client = client(env)?;
    let content = block_on(client.log(&args.job_id, stream))?
        .map_err(|e| Failure::Message(api_message(&e, &[400])))?;
    print_out(&content)
}
