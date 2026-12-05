//! The commands and what they share.

pub mod cancel;
pub mod internal;
pub mod log;
pub mod resources;
pub mod status;
pub mod submit;

use std::fmt::Display;
use std::future::Future;
use std::io::{self, ErrorKind, Write};
use std::process::ExitCode;

use qjob_client::{Client, ClientConfig, ClientError};

use crate::cli::{AdminCommand, Command};
use crate::env::Env;

/// Why a command failed.
#[derive(Debug)]
pub enum Failure {
    /// Not reported yet; `main` prints it as `Error: <message>`.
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
        Command::Dash(_) => not_implemented("dash"),
        Command::Completions { .. } => not_implemented("completions"),
        Command::Admin(AdminCommand::Unimplemented(args)) => {
            let name = args
                .first()
                .map_or_else(String::new, |a| format!(" {}", a.to_string_lossy()));
            not_implemented(&format!("admin{name}"))
        }
        Command::Internal(_) => unreachable!("internal commands are dispatched first"),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Message(message)) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
        Err(Failure::Reported) => ExitCode::FAILURE,
    }
}

fn not_implemented(name: &str) -> Outcome {
    Err(Failure::Message(format!(
        "`qjob {name}` is not implemented yet."
    )))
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
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(Failure::msg(e)),
        _ => Ok(()),
    }
}
