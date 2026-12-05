//! The commands and what they share.

pub mod admin;
pub mod cancel;
pub mod completions;
pub mod dash;
pub mod internal;
pub mod log;
pub mod reservation;
pub mod resources;
pub mod status;
pub mod submit;

use std::fmt::Display;
use std::future::Future;
use std::io::{self, BufRead, ErrorKind, Write};
use std::process::ExitCode;

use qjob_api::reservation::ReservationResponse;
use qjob_client::{Client, ClientConfig, ClientError};

use crate::cli::Command;
use crate::env::Env;
use crate::style;

/// Why a command failed.
#[derive(Debug)]
pub enum Failure {
    /// Not reported yet; `main` prints it as `error: <message>`.
    Message(String),
    /// Already reported on stderr; only the exit code remains.
    Reported,
}

impl Failure {
    /// A failure showing `error`'s text.
    pub fn msg(error: impl Display) -> Self {
        Self::Message(error.to_string())
    }
}

/// The result of a command.
pub type Outcome = Result<(), Failure>;

/// Runs a non-internal command and turns its outcome into the exit code.
pub fn run(command: Command, env: &Env) -> ExitCode {
    let outcome = match command {
        Command::Submit(args) => submit::run(&args, env),
        Command::Status(args) => status::run(&args, env),
        Command::Cancel(args) => cancel::run(&args, env),
        Command::Log(args) => log::run(&args, env),
        Command::Resources => resources::run(env),
        Command::Reservation(command) => reservation::run(&command, env),
        Command::Dash(args) => dash::run(&args, env),
        // `main` handles this before the env file is read; the arm only keeps the match total.
        Command::Completions { shell } => completions::run(shell),
        Command::Admin(command) => return admin::run(command, env),
        Command::Internal(_) => unreachable!("internal commands are dispatched first"),
    };
    report(outcome)
}

/// Prints the failure, if it is not reported yet, and returns the exit code.
pub fn report(outcome: Outcome) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Message(message)) => {
            style::error(message);
            ExitCode::FAILURE
        }
        Err(Failure::Reported) => ExitCode::FAILURE,
    }
}

/// Builds the API client from the settings of the environment.
pub fn client(env: &Env) -> Result<Client, Failure> {
    let config =
        ClientConfig::from_lookup(|name| env.get(name), env.home()).map_err(Failure::msg)?;
    Client::new(config).map_err(Failure::msg)
}

/// Runs `future` on a current-thread runtime created for it.
pub fn block_on<F: Future>(future: F) -> Result<F::Output, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Failure::msg)?;
    Ok(runtime.block_on(future))
}

/// Every reservation; none from a daemon older than reservations, which answers 404.
///
/// # Errors
///
/// Any [`ClientError`] other than a 404.
pub async fn reservations_or_none(
    client: &Client,
) -> Result<Vec<ReservationResponse>, ClientError> {
    match client.reservations().await {
        Ok(list) => Ok(list.reservations),
        Err(ClientError::Api { status: 404, .. }) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The text shown for an API error: the bare `detail` for the given statuses, else the
/// client's message.
pub fn api_message(error: &ClientError, bare_detail_for: &[u16]) -> String {
    match error {
        ClientError::Api { status, detail } if bare_detail_for.contains(status) => detail.clone(),
        other => other.to_string(),
    }
}

/// Prints `text` and a newline to stdout.
pub fn println_out(text: &str) -> Outcome {
    print_out(&format!("{text}\n"))
}

/// Prints `text` to stdout as it is; a closed pipe ends the output quietly.
pub fn print_out(text: &str) -> Outcome {
    let mut out = io::stdout().lock();
    quiet_pipe(out.write_all(text.as_bytes()).and_then(|()| out.flush()))
}

/// Prints `line` and a newline to stdout through anstream, which drops its styles unless
/// stdout is a terminal or colors are forced; a closed pipe ends the output quietly.
pub fn println_styled(line: impl Display) -> Outcome {
    let mut out = anstream::stdout().lock();
    quiet_pipe(writeln!(out, "{line}").and_then(|()| out.flush()))
}

/// Asks `question` with ` [y/N] ` on stdout and reads the answer from stdin; only `y` or
/// `yes` is a yes.
pub fn confirm(question: &str) -> Result<bool, Failure> {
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

/// Turns a write result into an outcome: a closed pipe is no failure.
fn quiet_pipe(result: io::Result<()>) -> Outcome {
    match result {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(Failure::msg(e)),
        _ => Ok(()),
    }
}
