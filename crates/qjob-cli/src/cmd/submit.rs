//! `qjob submit`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use qjob_api::job::{JobResponse, JobSubmitRequest};
use qjob_api::reservation::{ReservationResponse, WaitReason};
use qjob_client::{Client, ClientError};
use qjob_core::directive::parse_script;

use super::{Failure, Outcome, block_on, client, println_out, println_styled};
use crate::cli::SubmitArgs;
use crate::env::Env;
use crate::style;
use crate::table::{Screen, job_table, reservation_line};
use crate::volatile::{VolatileEnv, volatile_root};

/// Validates the script, warns about volatile locations, submits it and shows the new job.
pub fn run(args: &SubmitArgs, env: &Env) -> Outcome {
    let overrides = overrides(args);
    let script = Path::new(&args.script);
    parse_script(script, &overrides).map_err(Failure::msg)?;
    let script = fs::canonicalize(script).map_err(Failure::msg)?;
    let workdir = env::current_dir().map_err(Failure::msg)?;

    let volatile = VolatileEnv {
        tmpdir: dir_setting(env, "TMPDIR"),
        xdg_runtime_dir: dir_setting(env, "XDG_RUNTIME_DIR"),
    };
    for warning in volatile_warnings(&script, &workdir, &volatile) {
        style::warning(warning);
    }

    let request = JobSubmitRequest {
        script_path: script.to_string_lossy().into_owned(),
        workdir: Some(workdir.to_string_lossy().into_owned()),
        overrides,
    };
    let client = client(env)?;
    let (job, reservation) = block_on(submit(&client, &request))?.map_err(Failure::msg)?;
    println_styled(format_args!(
        "{} job {}",
        style::success("Submitted"),
        job.id
    ))?;
    let screen = Screen::detect();
    if let Some(line) = reservation_line(&job, reservation.as_ref(), &screen.tz) {
        println_out(&line)?;
    }
    println_styled(job_table(&[job], true, &screen))
}

/// Submits the job and, when it waits for its reservation to activate, reads that reservation.
///
/// The job is queued once the daemon answers, so a failure to read the reservation only leaves
/// out when it should be ready.
async fn submit(
    client: &Client,
    request: &JobSubmitRequest,
) -> Result<(JobResponse, Option<ReservationResponse>), ClientError> {
    let job = client.submit(request).await?;
    let reservation = match (&job.reservation, job.wait_reason) {
        (Some(name), Some(WaitReason::ReservationPending)) => {
            client.reservation(name).await.ok().flatten()
        }
        _ => None,
    };
    Ok((job, reservation))
}

/// The options given on the command line, as directive arguments in argv form.
fn overrides(args: &SubmitArgs) -> Vec<String> {
    [
        ("name", &args.name),
        ("cpus", &args.cpus),
        ("gpus", &args.gpus),
        ("mem", &args.mem),
        ("walltime", &args.walltime),
        ("priority", &args.priority),
        ("env", &args.env),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.as_ref().map(|v| [format!("--{key}"), v.clone()]))
    .flatten()
    .collect()
}

fn dir_setting(env: &Env, name: &str) -> Option<PathBuf> {
    env.get(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The text of one warning for each of the script and the working directory that is in a
/// volatile place.
fn volatile_warnings(script: &Path, workdir: &Path, env: &VolatileEnv) -> Vec<String> {
    [script, workdir]
        .into_iter()
        .filter_map(|path| {
            let root = volatile_root(path, env)?;
            Some(format!(
                "{} is under {}, which may be cleaned up when your session ends.\n\
                 Job scripts, logs and working files should live in a persistent directory.",
                path.display(),
                root.display()
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_text() {
        let warnings = volatile_warnings(
            Path::new("/tmp/a/job.sh"),
            Path::new("/home/u/work"),
            &VolatileEnv::default(),
        );
        assert_eq!(
            warnings,
            [
                "/tmp/a/job.sh is under /tmp, which may be cleaned up when your session ends.\n\
                 Job scripts, logs and working files should live in a persistent directory."
            ]
        );
    }

    #[test]
    fn script_and_workdir_are_checked_separately() {
        let env = VolatileEnv::default();
        let both = volatile_warnings(Path::new("/tmp/job.sh"), Path::new("/dev/shm/w"), &env);
        assert_eq!(both.len(), 2);
        assert!(both[1].starts_with("/dev/shm/w is under /dev/shm,"));
        let none = volatile_warnings(Path::new("/home/u/j.sh"), Path::new("/home/u"), &env);
        assert_eq!(none.len(), 0);
    }

    #[test]
    fn overrides_follow_python_order() {
        let args = SubmitArgs {
            script: "j.sh".into(),
            name: Some("n".into()),
            cpus: None,
            gpus: Some("2".into()),
            mem: None,
            walltime: None,
            priority: Some("high".into()),
            env: Some("A,B".into()),
        };
        assert_eq!(
            overrides(&args),
            [
                "--name",
                "n",
                "--gpus",
                "2",
                "--priority",
                "high",
                "--env",
                "A,B"
            ]
        );
    }
}
