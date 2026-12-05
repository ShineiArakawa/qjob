//! Runs `qjob internal supervise` on real jobs without a cgroup; only the root-only test
//! drops privileges.

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use common::{Finished, JobDir};
use nix::errno::Errno;
use nix::sys::signal::Signal;
use nix::unistd::{Uid, User, geteuid};
use qjob_spawn::Credentials;
use qjob_supervisor::procfs;
use qjob_supervisor::protocol::{EndReason, JobResult, RESULT_FILE, SPEC_FILE, SUPERVISOR_FILE};

/// Asserts a clean supervisor exit and returns the job's result.
fn finished_ok(job: &JobDir, finished: &Finished) -> JobResult {
    assert_eq!(finished.status.code(), Some(0), "{}", finished.stderr);
    job.result().expect("result.json")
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
    let mut job = JobDir::new("trap '' TERM; : > trapped; sleep 30");
    job.spec.walltime_sec = Some(1);
    job.spec.term_grace_sec = 1;
    job.write_spec();
    let finished = job.run();
    assert!(
        job.dir.path().join("trapped").exists(),
        "the job did not set its trap within the walltime"
    );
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
    let supervisor = job.start();
    let record = supervisor.wait_for_job();
    sleep(Duration::from_secs(1));
    supervisor.signal(Signal::SIGTERM);
    let result = finished_ok(&job, &supervisor.wait());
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
    let supervisor = job.start();
    let record = supervisor.wait_for_job();
    assert_eq!(record.pid, supervisor.pid());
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
    let result = finished_ok(&job, &supervisor.wait());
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
    let mut job = JobDir::new("trap '' TERM; : > trapped; sleep 30");
    job.spec.term_grace_sec = 30;
    job.write_spec();
    let supervisor = job.start();
    supervisor.wait_for_file("trapped");
    supervisor.signal(Signal::SIGTERM);
    sleep(Duration::from_millis(500));
    supervisor.signal(Signal::SIGTERM);
    let finished = supervisor.wait();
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

#[test]
fn sigint_terminates_like_sigterm() {
    let job = JobDir::new("sleep 30");
    let supervisor = job.start();
    supervisor.wait_for_job();
    supervisor.signal(Signal::SIGINT);
    let result = finished_ok(&job, &supervisor.wait());
    assert_eq!(result.reason, Some(EndReason::Terminated));
    assert_eq!(result.exit_code, Some(-15));
}

#[test]
fn sighup_and_sigpipe_are_ignored() {
    let job = JobDir::new("until [ -e go ]; do sleep 0.05; done");
    let mut supervisor = job.start();
    supervisor.wait_for_job();
    supervisor.signal(Signal::SIGHUP);
    supervisor.signal(Signal::SIGPIPE);
    sleep(Duration::from_millis(200));
    assert!(supervisor.is_running());
    fs::write(job.dir.path().join("go"), "").unwrap();
    let result = finished_ok(&job, &supervisor.wait());
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.reason, None);
}

/// Sorted numbers of a line such as `id -G` prints, after an optional `label:`.
fn sorted_ids(line: &str) -> Vec<u32> {
    let numbers = line.split_once(':').map_or(line, |(_, rest)| rest);
    let mut ids: Vec<u32> = numbers
        .split_whitespace()
        .map(|id| id.parse().unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

/// A uid and gid without a passwd entry: the job runs as exactly them and their groups, its
/// logs are theirs, and the state files stay root's and private.
#[test]
#[ignore = "requires root"]
fn runs_as_a_numeric_identity() {
    const UID: u32 = 54_321;
    const GID: u32 = 54_322;
    const EXTRA_GROUP: u32 = 54_323;
    assert!(geteuid().is_root(), "run as root");
    // POSIX lets getpwuid_r report an absent user with an errno instead of a null result, as
    // NSS's `sss` does when sssd is not running.
    let lookup = User::from_uid(Uid::from_raw(UID));
    assert!(
        matches!(
            lookup,
            Ok(None) | Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM)
        ),
        "{lookup:?}"
    );
    // Script and logs where the identity may write; the state files stay in the job directory.
    let work = tempfile::tempdir().unwrap();
    std::os::unix::fs::chown(work.path(), Some(UID), Some(GID)).unwrap();
    let script = work.path().join("ids.sh");
    fs::write(
        &script,
        "id -u; id -g; id -G; grep -E '^(Uid|Gid|Groups):' /proc/self/status\n",
    )
    .unwrap();
    let mut job = JobDir::new("echo never");
    job.spec.script_path = script;
    job.spec.workdir = work.path().to_path_buf();
    job.spec.log_stdout = work.path().join("ids.stdout.log");
    job.spec.log_stderr = work.path().join("ids.stderr.log");
    job.spec.credentials = Some(Credentials {
        uid: UID,
        gid: GID,
        groups: vec![GID, EXTRA_GROUP],
    });
    job.write_spec();

    let result = finished_ok(&job, &job.run());

    let errors = fs::read_to_string(&job.spec.log_stderr).unwrap();
    assert_eq!(result.exit_code, Some(0), "{errors}");
    let output = fs::read_to_string(&job.spec.log_stdout).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 6, "{output}");
    assert_eq!(lines[0], UID.to_string());
    assert_eq!(lines[1], GID.to_string());
    assert_eq!(sorted_ids(lines[2]), [GID, EXTRA_GROUP]);
    assert_eq!(sorted_ids(lines[3]), [UID; 4]);
    assert_eq!(sorted_ids(lines[4]), [GID; 4]);
    assert_eq!(sorted_ids(lines[5]), [GID, EXTRA_GROUP]);
    for log in [&job.spec.log_stdout, &job.spec.log_stderr] {
        let meta = fs::metadata(log).unwrap();
        assert_eq!((meta.uid(), meta.gid()), (UID, GID), "{}", log.display());
    }
    for file in [SUPERVISOR_FILE, RESULT_FILE] {
        let meta = fs::metadata(job.dir.path().join(file)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{file}");
        assert_eq!((meta.uid(), meta.gid()), (0, 0), "{file}");
    }
}
