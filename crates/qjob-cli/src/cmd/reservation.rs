//! `qjob reservation`.

use std::io::{self, BufRead};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use qjob_api::reservation::{
    ReservationCreateRequest, ReservationResponse, ReservationUpdateRequest,
};
use qjob_client::{Client, ClientError};
use qjob_core::units::py_repr;

use super::admin::resources::{parse_gpu_ids, parse_mem};
use super::{
    Failure, Outcome, api_message, block_on, client, print_out, println_out, println_styled,
};
use crate::cli::{DeadlineArgs, ReservationCommand, ReservationCreateArgs, ReservationUpdateArgs};
use crate::env::Env;
use crate::style;
use crate::table::{reservation_detail, reservation_table, shown};
use crate::timearg::{parse_duration, parse_time};

/// Statuses whose `detail` is shown as it is: the daemon says there what to do instead.
const BARE_DETAIL: [u16; 5] = [400, 403, 404, 409, 422];

/// The message for a daemon without `GET /auth/whoami`.
const NO_IDENTITY: &str =
    "The daemon cannot tell who you are: it is older than this qjob. Restart it.";

/// Runs a `qjob reservation` command.
///
/// Arguments are checked before any request. A command without `NAME` acts on the reservation
/// whose owner or member the daemon takes the caller for.
pub fn run(command: &ReservationCommand, env: &Env) -> Outcome {
    match command {
        ReservationCommand::Create(args) => {
            let request = create_request(args, Timestamp::now(), &TimeZone::system())
                .map_err(Failure::Message)?;
            let client = client(env)?;
            let created =
                block_on(client.create_reservation(&request))?.map_err(|e| api_failure(&e))?;
            print_result("Created", &created)
        }
        ReservationCommand::List => {
            let client = client(env)?;
            let list = block_on(client.reservations())?.map_err(|e| api_failure(&e))?;
            println_out(&reservation_table(&list))
        }
        ReservationCommand::Show { name } => {
            let client = client(env)?;
            let reservation = block_on(show(&client, name.as_deref()))??;
            println_out(&reservation_detail(&reservation))
        }
        ReservationCommand::Update(args) => {
            let request = update_request(args, Timestamp::now(), &TimeZone::system())
                .map_err(Failure::Message)?;
            let client = client(env)?;
            let updated = block_on(update(&client, args.name.as_deref(), &request))??;
            print_result("Updated", &updated)
        }
        ReservationCommand::Leave { yes } => {
            let client = client(env)?;
            block_on(leave(&client, *yes))?
        }
        ReservationCommand::Release { name, yes } => {
            let client = client(env)?;
            block_on(release(&client, name.as_deref(), *yes))?
        }
    }
}

/// The create request, checked as the daemon would.
fn create_request(
    args: &ReservationCreateArgs,
    now: Timestamp,
    zone: &TimeZone,
) -> Result<ReservationCreateRequest, String> {
    let (until, for_sec) = deadline(&args.deadline, now, zone)?;
    let request = ReservationCreateRequest {
        name: args.name.clone(),
        owner: args.owner.clone(),
        members: args.members.clone(),
        gpu_ids: args.gpu_ids.as_deref().map(parse_gpu_ids).transpose()?,
        gpus: args.gpus,
        cpus: args.cpus,
        mem_mb: args.mem.as_deref().map(parse_mem).transpose()?,
        until,
        for_sec,
        forever: args.deadline.forever,
    };
    request.validate()?;
    Ok(request)
}

/// The update request, checked as the daemon would.
fn update_request(
    args: &ReservationUpdateArgs,
    now: Timestamp,
    zone: &TimeZone,
) -> Result<ReservationUpdateRequest, String> {
    let (until, for_sec) = deadline(&args.deadline, now, zone)?;
    let request = ReservationUpdateRequest {
        gpu_ids: args.gpu_ids.as_deref().map(parse_gpu_ids).transpose()?,
        cpus: args.cpus,
        mem_mb: args.mem.as_deref().map(parse_mem).transpose()?,
        until,
        for_sec,
        forever: args.deadline.forever,
        add_members: args.add_members.clone(),
        remove_members: args.remove_members.clone(),
    };
    if request == ReservationUpdateRequest::default() {
        return Err(
            "specify at least one of --gpu-ids, --cpus, --mem, --until, --for, \
                    --forever, --add-member, --remove-member."
                .into(),
        );
    }
    request.validate()?;
    Ok(request)
}

/// `--until` as a timestamp and `--for` as seconds.
fn deadline(
    args: &DeadlineArgs,
    now: Timestamp,
    zone: &TimeZone,
) -> Result<(Option<Timestamp>, Option<u32>), String> {
    Ok((
        args.until
            .as_deref()
            .map(|v| parse_time(v, now, zone))
            .transpose()?,
        args.for_duration
            .as_deref()
            .map(parse_duration)
            .transpose()?,
    ))
}

async fn show(client: &Client, name: Option<&str>) -> Result<ReservationResponse, Failure> {
    match name {
        Some(name) => client
            .reservation(name)
            .await
            .map_err(|e| api_failure(&e))?
            .ok_or_else(|| not_found(name)),
        None => Ok(mine(client).await?.1),
    }
}

async fn update(
    client: &Client,
    name: Option<&str>,
    request: &ReservationUpdateRequest,
) -> Result<ReservationResponse, Failure> {
    let name = match name {
        Some(name) => name.to_owned(),
        None => mine(client).await?.1.name,
    };
    client
        .update_reservation(&name, request)
        .await
        .map_err(|e| api_failure(&e))
}

/// Takes the caller, and nobody else, out of the members of their reservation.
async fn leave(client: &Client, yes: bool) -> Outcome {
    let (me, reservation) = mine(client).await?;
    let name = reservation.name;
    if !yes && !confirmed(&format!("Leave reservation {}?", py_repr(&name)))? {
        return Err(aborted());
    }
    let request = ReservationUpdateRequest {
        remove_members: vec![me],
        ..ReservationUpdateRequest::default()
    };
    client
        .update_reservation(&name, &request)
        .await
        .map_err(|e| api_failure(&e))?;
    println_styled(format_args!(
        "{} reservation {}",
        style::success("Left"),
        shown(&name)
    ))
}

async fn release(client: &Client, name: Option<&str>, yes: bool) -> Outcome {
    let name = match name {
        Some(name) => name.to_owned(),
        None => mine(client).await?.1.name,
    };
    if !yes && !confirmed(&format!("Release reservation {}?", py_repr(&name)))? {
        return Err(aborted());
    }
    if !client
        .release_reservation(&name)
        .await
        .map_err(|e| api_failure(&e))?
    {
        return Err(not_found(&name));
    }
    println_styled(format_args!(
        "{} reservation {}",
        style::success("Released"),
        shown(&name)
    ))
}

/// Who the daemon takes the caller for, and the reservation they own or are a member of.
async fn mine(client: &Client) -> Result<(String, ReservationResponse), Failure> {
    let me = client
        .whoami()
        .await
        .map_err(Failure::msg)?
        .ok_or_else(|| Failure::Message(NO_IDENTITY.into()))?
        .username;
    let list = client.reservations().await.map_err(|e| api_failure(&e))?;
    let reservation = list
        .reservations
        .into_iter()
        .find(|r| r.owner == me || r.members.contains(&me))
        .ok_or_else(|| Failure::Message("You are not a member of any reservation.".into()))?;
    Ok((me, reservation))
}

/// `<verb> reservation <name>`, then the reservation as `show` prints it.
fn print_result(verb: &str, reservation: &ReservationResponse) -> Outcome {
    println_styled(format_args!(
        "{} reservation {}",
        style::success(verb),
        shown(&reservation.name)
    ))?;
    println_out(&reservation_detail(reservation))
}

/// Asks on stdout and reads the answer from stdin; only `y` or `yes` is a yes.
fn confirmed(question: &str) -> Result<bool, Failure> {
    print_out(&format!("{question} [y/N] "))?;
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

fn aborted() -> Failure {
    Failure::Message("Aborted. Nothing was changed.".into())
}

fn not_found(name: &str) -> Failure {
    Failure::Message(format!("Reservation {} not found.", py_repr(name)))
}

fn api_failure(error: &ClientError) -> Failure {
    Failure::Message(api_message(error, &BARE_DETAIL))
}
