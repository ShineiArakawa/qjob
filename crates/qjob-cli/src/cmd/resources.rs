//! `qjob resources`.

use super::{Failure, Outcome, block_on, client, println_out};
use crate::env::Env;
use crate::table::resources_view;

/// Shows the resource configuration and usage.
pub fn run(env: &Env) -> Outcome {
    let client = client(env)?;
    let resources = block_on(client.resources())?.map_err(Failure::msg)?;
    println_out(&resources_view(&resources))
}
