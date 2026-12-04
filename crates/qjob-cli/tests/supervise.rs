//! Runs `qjob internal supervise` on real jobs, without a cgroup or a privilege drop.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{Finished, JobDir};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use qjob_supervisor::procfs;
use qjob_supervisor::protocol::{EndReason, JobResult, RESULT_FILE, SPEC_FILE, SUPERVISOR_FILE};

/// Asserts a clean supervisor exit and returns the job's result.
fn finished_ok(job: &JobDir, finished: &Finished) -> JobResult {
    assert_eq!(finished.status.code(), Some(0), "{}", finished.stderr);
    job.result().expect("result.json")
}

fn send(pid: u32, signal: Signal) {
    kill(Pid::from_raw(pid.try_into().unwrap()), signal).unwrap();
}

fn process_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn success() {
    let job = JobDir::new(r#"echo "$QJOB_JOB_ID $CUDA_VISIBLE_DEVICES""#);
    let result = finished_ok(&job, &job.run());
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.reason, None);
    let expected = format!(
        "{} {}\n",
        job.spec.env["QJOB_JOB_ID"], job.spec.env["CUDA_VISIBLE_DEVICES"]
    );
    assert_eq!(job.stdout(), expected);
    assert!(result.started_at.is_some());
}

#[test]
fn stderr_is_captured() {
    let job = JobDir::new("echo 'error output' >&2");
    assert_eq!(finished_ok(&job, &job.run()).exit_code, Some(0));
    assert_eq!(
        fs::read_to_string(&job.spec.log_stderr).unwrap(),
        "error output\n"
    );
    assert_eq!(job.stdout(), "");
}

#[test]
fn runs_in_workdir() {
    let mut job = JobDir::new("pwd");
    job.spec.workdir = job.dir.path().join("submit-dir");
    fs::create_dir(&job.spec.workdir).unwrap();
    job.write_spec();
    assert_eq!(finished_ok(&job, &job.run()).exit_code, Some(0));
    assert_eq!(job.stdout(), format!("{}\n", job.spec.workdir.display()));
}

#[test]
fn nonzero_exit() {
    let job = JobDir::new("exit 3");
    assert_eq!(finished_ok(&job, &job.run()).exit_code, Some(3));
}

#[test]
fn killed_by_signal() {
    let job = JobDir::new("kill -9 $$");
    let result = finished_ok(&job, &job.run());
    assert_eq!(result.exit_code, Some(-9));
    assert_eq!(result.reason, None);
}

#[test]
fn walltime() {
    let mut job = JobDir::new("sleep 30");
    job.spec.walltime_sec = Some(1);
    job.write_spec();
    let finished = job.run();
    let result = finished_ok(&job, &finished);
    assert_eq!(result.reason, Some(EndReason::Walltime));
    assert_eq!(result.exit_code, Some(-15));
    assert!(
        finished.elapsed < Duration::from_secs(5),
        "{:?}",
        finished.elapsed
    );
}

#[test]
fn sigterm_is_escalated() {
    let mut job = JobDir::new("trap '' TERM; sleep 30");
    job.spec.walltime_sec = Some(1);
    job.spec.term_grace_sec = 1;
    job.write_spec();
    let finished = job.run();
    let result = finished_ok(&job, &finished);
    assert_eq!(result.reason, Some(EndReason::Walltime));
    assert_eq!(result.exit_code, Some(-9));
    assert!(
        finished.elapsed < Duration::from_secs(6),
        "{:?}",
        finished.elapsed
    );
}

#[test]
fn terminated_from_outside() {
    let job = JobDir::new("sleep 30");
    let started = Instant::now();
    let supervisor = job.supervise();
    let record = job.wait_for_job();
    sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
    send(supervisor.id(), Signal::SIGTERM);
    let result = finished_ok(&job, &job.wait(supervisor, started));
    assert_eq!(result.reason, Some(EndReason::Terminated));
    assert_eq!(result.exit_code, Some(-15));
    let job_pid = record.job_pid.unwrap();
    assert_ne!(
        procfs::process_start_time(job_pid).unwrap(),
        record.job_start_time,
        "the job's process {job_pid} is still there"
    );
}

#[test]
fn background_children_are_killed() {
    let job = JobDir::new("sleep 300 & echo $! > child.pid; exit 0");
    let result = finished_ok(&job, &job.run());
    assert_eq!(result.exit_code, Some(0));
    let pid: u32 = fs::read_to_string(job.dir.path().join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!process_exists(pid), "background child {pid} survived");
}

#[test]
fn spawn_failure_unwritable_logs() {
    let mut job = JobDir::new("echo never");
    let read_only = job.dir.path().join("read-only");
    fs::create_dir(&read_only).unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
    job.spec.log_stdout = read_only.join("out.log");
    job.spec.log_stderr = read_only.join("err.log");
    job.write_spec();
    let result = finished_ok(&job, &job.run());
    assert_eq!(result.reason, Some(EndReason::Spawn));
    assert_eq!(result.exit_code, None);
    assert_ne!(result.message.unwrap_or_default(), "");
}

#[test]
fn spawn_failure_missing_workdir() {
    let mut job = JobDir::new("echo never");
    job.spec.workdir = job.dir.path().join("missing");
    job.write_spec();
    let result = finished_ok(&job, &job.run());
    assert_eq!(result.reason, Some(EndReason::Spawn));
    assert_eq!(result.exit_code, None);
}

#[test]
fn record_is_written() {
    let job = JobDir::new("sleep 2");
    let started = Instant::now();
    let supervisor = job.supervise();
    let record = job.wait_for_job();
    assert_eq!(record.pid, supervisor.id());
    assert_eq!(record.boot_id, procfs::boot_id().unwrap());
    assert_eq!(
        procfs::process_start_time(record.pid).unwrap(),
        Some(record.start_time)
    );
    let job_pid = record.job_pid.unwrap();
    assert_eq!(
        procfs::process_start_time(job_pid).unwrap(),
        record.job_start_time
    );
    let result = finished_ok(&job, &job.wait(supervisor, started));
    assert_eq!(result.exit_code, Some(0));
}

#[test]
fn corrupt_spec() {
    let job = JobDir::new("echo never");
    let spec = job.dir.path().join(SPEC_FILE);
    let text = fs::read(&spec).unwrap();
    fs::write(&spec, &text[..text.len() / 2]).unwrap();
    let finished = job.run();
    assert_eq!(finished.status.code(), Some(1), "{}", finished.stderr);
    assert!(!finished.stderr.contains("panicked"), "{}", finished.stderr);
    assert_eq!(finished.stderr.lines().count(), 1, "{}", finished.stderr);
    assert!(job.result().is_none());
    assert_eq!(job.stdout(), "");
}

#[test]
fn second_sigterm_escalates() {
    let mut job = JobDir::new("trap '' TERM; sleep 30");
    job.spec.term_grace_sec = 30;
    job.write_spec();
    let started = Instant::now();
    let supervisor = job.supervise();
    job.wait_for_job();
    send(supervisor.id(), Signal::SIGTERM);
    sleep(Duration::from_millis(500));
    send(supervisor.id(), Signal::SIGTERM);
    let finished = job.wait(supervisor, started);
    let result = finished_ok(&job, &finished);
    assert_eq!(result.reason, Some(EndReason::Terminated));
    assert_eq!(result.exit_code, Some(-9));
    assert!(
        finished.elapsed < Duration::from_secs(5),
        "{:?}",
        finished.elapsed
    );
}

#[test]
fn refuses_existing_result() {
    let job = JobDir::new("echo never");
    let result = job.dir.path().join(RESULT_FILE);
    fs::write(&result, "previous").unwrap();
    let finished = job.run();
    assert_eq!(finished.status.code(), Some(1), "{}", finished.stderr);
    assert_eq!(fs::read_to_string(&result).unwrap(), "previous");
    assert!(!job.dir.path().join(SUPERVISOR_FILE).exists());
    assert_eq!(job.stdout(), "");
}
