//! `qjob resources`.

use qjob_api::reservation::ReservationResponse;
use qjob_api::resource::ResourceResponse;
use qjob_client::{Client, ClientError};

use super::{Failure, Outcome, block_on, client, println_styled, reservations_or_none};
use crate::env::Env;
use crate::table::{Screen, resources_view};

/// Shows the resource configuration and usage, and how the reservations divide them.
pub fn run(env: &Env) -> Outcome {
    let client = client(env)?;
    let (resources, reservations) = block_on(fetch(&client))?.map_err(Failure::msg)?;
    println_styled(resources_view(&resources, &reservations, &Screen::detect()))
}

async fn fetch(
    client: &Client,
) -> Result<(ResourceResponse, Vec<ReservationResponse>), ClientError> {
    Ok((
        client.resources().await?,
        reservations_or_none(client).await?,
    ))
}
