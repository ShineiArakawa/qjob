//! `qjob status`.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use qjob_api::job::JobListQuery;
use qjob_core::units::py_repr;

use super::{Failure, Outcome, api_message, block_on, client, println_out};
use crate::cli::{DEFAULT_STATUS_LIMIT, MAX_STATUS_LIMIT, StatusArgs};
use crate::env::Env;
use crate::table::{job_detail, job_table};

/// Job states that `--state` accepts.
pub const JOB_STATES: [&str; 6] = [
    "queued",
    "running",
    "cancelling",
    "done",
    "failed",
    "cancelled",
];
/// Keys that `--sort` accepts.
pub const JOB_SORT_KEYS: [&str; 5] = ["submitted", "started", "finished", "priority", "user"];

/// A checked `status` request.
#[derive(Debug, PartialEq)]
struct Plan {
    states: Option<Vec<String>>,
    since: Option<Timestamp>,
    sort: String,
}

/// Shows one job in detail, or lists jobs.
pub fn run(args: &StatusArgs, env: &Env) -> Outcome {
    let plan = check(args, Timestamp::now()).map_err(Failure::Message)?;
    let client = client(env)?;

    if let Some(id) = &args.job_id {
        let job = block_on(client.job(id))?.map_err(Failure::msg)?;
        let job = job.ok_or_else(|| Failure::Message(format!("Job {} not found.", py_repr(id))))?;
        return println_out(&job_detail(&job));
    }

    let user = if args.all_users {
        None
    } else {
        args.user
            .clone()
            .filter(|u| !u.is_empty())
            .or_else(|| env.get("USER").map(|u| u.to_string_lossy().into_owned()))
    };
    let mut query = JobListQuery {
        user,
        all_users: args.all_users,
        state: plan.states.map(|s| s.join(",")),
        since: plan.since,
        sort: plan.sort,
        limit: 0,
        offset: 0,
    };
    let list_error = |e| Failure::Message(api_message(&e, &[400]));
    let (jobs, truncated) = if args.show_all {
        (
            block_on(client.all_jobs(&query))?.map_err(list_error)?,
            false,
        )
    } else {
        let wanted = args.limit.unwrap_or(DEFAULT_STATUS_LIMIT);
        let display = usize::try_from(wanted).unwrap_or(1);
        query.limit = u32::try_from((wanted + 1).min(MAX_STATUS_LIMIT)).unwrap_or(1);
        let mut jobs = block_on(client.jobs(&query))?.map_err(list_error)?.jobs;
        let truncated = jobs.len() > display;
        jobs.truncate(display);
        (jobs, truncated)
    };

    if jobs.is_empty() {
        return println_out("No jobs found.");
    }
    println_out(&job_table(&jobs, true))?;
    if truncated {
        println_out("...")?;
    }
    Ok(())
}

/// Rejects bad argument combinations and values, in the order Python checks them.
fn check(args: &StatusArgs, now: Timestamp) -> Result<Plan, String> {
    if args.all_users && args.user.is_some() {
        return Err("--all-users and --user cannot be combined.".into());
    }
    if args.show_all && args.limit.is_some() {
        return Err("--all and --limit cannot be combined.".into());
    }
    if let Some(limit) = args.limit {
        if limit <= 0 {
            return Err("--limit must be greater than 0.".into());
        }
        if limit > MAX_STATUS_LIMIT {
            return Err(format!("--limit must be <= {MAX_STATUS_LIMIT}."));
        }
    }
    Ok(Plan {
        states: args.state_filter.as_deref().map(parse_states).transpose()?,
        since: args
            .since_filter
            .as_deref()
            .map(|v| parse_since(v, now))
            .transpose()?,
        sort: parse_sort(&args.sort_key)?,
    })
}

fn parse_states(value: &str) -> Result<Vec<String>, String> {
    if value.trim().is_empty() {
        return Err("state filter must not be empty.".into());
    }
    let mut states: Vec<String> = Vec::new();
    for raw in value.split(',') {
        let state = raw.trim();
        if state.is_empty() {
            return Err("state filter must not contain empty entries.".into());
        }
        if !JOB_STATES.contains(&state) {
            return Err(format!(
                "Invalid state {}. Valid values: {}.",
                py_repr(state),
                JOB_STATES.join(", ")
            ));
        }
        states.push(state.to_owned());
    }
    let mut unique = states.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != states.len() {
        return Err("state filter must not contain duplicates.".into());
    }
    Ok(states)
}

fn parse_sort(value: &str) -> Result<String, String> {
    if JOB_SORT_KEYS.contains(&value) {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "Invalid sort {}. Valid values: {}.",
            py_repr(value),
            JOB_SORT_KEYS.join(", ")
        ))
    }
}

/// Reads `24h`, `30m`, `1.5d`, a date, or a date-time; offset-less times are local time.
fn parse_since(value: &str, now: Timestamp) -> Result<Timestamp, String> {
    let bad = || "since filter must be a duration like 24h or an ISO date/time.".to_owned();
    let raw = value.trim();
    let Some(last) = raw.chars().last() else {
        return Err("since filter must not be empty.".into());
    };
    let amount_text = &raw[..raw.len() - last.len_utf8()];
    let unit_secs = match last.to_ascii_lowercase() {
        'm' => Some(60.0),
        'h' => Some(3600.0),
        'd' => Some(86400.0),
        _ => None,
    };
    if let (Some(unit), false) = (unit_secs, amount_text.is_empty()) {
        let amount = amount_text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|a| a.is_finite() && *a > 0.0);
        let amount = amount.ok_or("relative since filter must be a positive duration.")?;
        let delta = SignedDuration::try_from_secs_f64(amount * unit).map_err(|_| bad())?;
        return now.checked_sub(delta).map_err(|_| bad());
    }

    let local = TimeZone::system();
    let civil = if raw.len() == 10 {
        raw.parse::<Date>()
            .map(|d| d.at(0, 0, 0, 0))
            .map_err(|_| bad())?
    } else if let Ok(timestamp) = raw.parse::<Timestamp>() {
        return Ok(timestamp);
    } else {
        raw.parse::<DateTime>().map_err(|_| bad())?
    };
    local.to_timestamp(civil).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> StatusArgs {
        StatusArgs {
            job_id: None,
            user: None,
            show_all: false,
            all_users: false,
            limit: None,
            state_filter: None,
            since_filter: None,
            sort_key: "submitted".into(),
        }
    }

    fn error(args: &StatusArgs) -> String {
        check(args, Timestamp::UNIX_EPOCH).unwrap_err()
    }

    #[test]
    fn mutually_exclusive_options() {
        let all_users_and_user = StatusArgs {
            all_users: true,
            user: Some("u".into()),
            ..args()
        };
        assert_eq!(
            error(&all_users_and_user),
            "--all-users and --user cannot be combined."
        );
        let all_and_limit = StatusArgs {
            show_all: true,
            limit: Some(3),
            ..args()
        };
        assert_eq!(
            error(&all_and_limit),
            "--all and --limit cannot be combined."
        );
    }

    #[test]
    fn limit_bounds() {
        let limit = |n| StatusArgs {
            limit: Some(n),
            ..args()
        };
        assert_eq!(error(&limit(0)), "--limit must be greater than 0.");
        assert_eq!(error(&limit(-4)), "--limit must be greater than 0.");
        assert_eq!(error(&limit(1001)), "--limit must be <= 1000.");
        assert!(check(&limit(1000), Timestamp::UNIX_EPOCH).is_ok());
    }

    #[test]
    fn states() {
        assert_eq!(
            parse_states("queued, running").unwrap(),
            ["queued", "running"]
        );
        assert_eq!(
            parse_states(" ").unwrap_err(),
            "state filter must not be empty."
        );
        assert_eq!(
            parse_states("queued,").unwrap_err(),
            "state filter must not contain empty entries."
        );
        assert_eq!(
            parse_states("bogus").unwrap_err(),
            "Invalid state 'bogus'. Valid values: queued, running, cancelling, done, failed, cancelled."
        );
        assert_eq!(
            parse_states("done,done").unwrap_err(),
            "state filter must not contain duplicates."
        );
    }

    #[test]
    fn sort() {
        assert_eq!(parse_sort("priority").unwrap(), "priority");
        assert_eq!(
            parse_sort("size").unwrap_err(),
            "Invalid sort 'size'. Valid values: submitted, started, finished, priority, user."
        );
    }

    #[test]
    fn since_durations() {
        let now: Timestamp = "2026-05-02T12:00:00Z".parse().unwrap();
        let at = |s: &str| parse_since(s, now).unwrap().to_string();
        assert_eq!(at("24h"), "2026-05-01T12:00:00Z");
        assert_eq!(at("30M"), "2026-05-02T11:30:00Z");
        assert_eq!(at("1.5d"), "2026-05-01T00:00:00Z");
        for bad in ["0h", "-1h", "xh", "nanh"] {
            assert_eq!(
                parse_since(bad, now).unwrap_err(),
                "relative since filter must be a positive duration.",
                "{bad}"
            );
        }
    }

    #[test]
    fn since_absolute() {
        let now = Timestamp::UNIX_EPOCH;
        assert_eq!(
            parse_since("2026-05-01T09:00:00+09:00", now)
                .unwrap()
                .to_string(),
            "2026-05-01T00:00:00Z"
        );
        assert_eq!(
            parse_since("2026-05-01T00:00:00Z", now)
                .unwrap()
                .to_string(),
            "2026-05-01T00:00:00Z"
        );
        let local = parse_since("2026-05-01", now).unwrap();
        let expected = TimeZone::system()
            .to_timestamp("2026-05-01T00:00:00".parse::<DateTime>().unwrap())
            .unwrap();
        assert_eq!(local, expected);
        assert!(parse_since("2026-05-01T10:30:00", now).is_ok());
        for bad in ["yesterday", "2026-13-45", "h"] {
            assert_eq!(
                parse_since(bad, now).unwrap_err(),
                "since filter must be a duration like 24h or an ISO date/time.",
                "{bad}"
            );
        }
        assert_eq!(
            parse_since("  ", now).unwrap_err(),
            "since filter must not be empty."
        );
    }
}
