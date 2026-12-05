//! `qjob dash`.

use std::io::{IsTerminal, stdout};
use std::time::Duration;

use super::{Failure, Outcome, block_on, client};
use crate::cli::DashArgs;
use crate::dashboard;
use crate::env::Env;

/// Opens the dashboard; it needs a terminal on standard output.
pub fn run(args: &DashArgs, env: &Env) -> Outcome {
    if !stdout().is_terminal() {
        return Err(Failure::Message("qjob dash needs a terminal.".into()));
    }
    let refresh = refresh_interval(args.refresh)?;
    let client = client(env)?;
    block_on(dashboard::run(client, refresh))?.map_err(Failure::msg)
}

/// The refresh option as a duration; it must be a positive number of seconds.
fn refresh_interval(seconds: f64) -> Result<Duration, Failure> {
    if seconds > 0.0
        && let Ok(interval) = Duration::try_from_secs_f64(seconds)
    {
        return Ok(interval);
    }
    Err(Failure::Message(
        "--refresh must be a positive number of seconds.".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_must_be_positive_and_finite() {
        assert_eq!(refresh_interval(2.0).unwrap(), Duration::from_secs(2));
        assert_eq!(refresh_interval(0.25).unwrap(), Duration::from_millis(250));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300] {
            assert!(refresh_interval(bad).is_err(), "{bad}");
        }
    }
}
