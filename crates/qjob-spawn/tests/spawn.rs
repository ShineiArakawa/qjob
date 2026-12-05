//! Spawns real child processes as the current user.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

use nix::sys::signal::{SigSet, SigmaskHow, Signal, pthread_sigmask};
use qjob_spawn::{Credentials, Output, SpawnSpec, pidfd_open, pidfd_send_signal, spawn};

fn spec(program: &str, args: &[&str]) -> SpawnSpec {
    SpawnSpec {
        program: program.into(),
        args: args.iter().map(Into::into).collect(),
        env: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
        cwd: None,
        cgroup_procs: None,
        new_session: false,
        cpu_affinity: None,
        credentials: None,
        stdout: Output::Null,
        stderr: Output::Null,
    }
}

/// Runs `spec` to completion with stdout sent to a file and returns what it wrote.
fn stdout_of(mut spec: SpawnSpec) -> String {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.log");
    spec.stdout = Output::File(out.clone());
    let status = spawn(&spec).unwrap().wait().unwrap();
    assert!(status.success(), "{status}");
    fs::read_to_string(out).unwrap()
}

fn umask() -> u32 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .unwrap();
    u32::from_str_radix(value.trim(), 8).unwrap()
}

/// Child PIDs forked by the calling thread, zombies included.
fn children_of_this_thread() -> String {
    fs::read_to_string("/proc/thread-self/children").unwrap()
}

fn assert_no_child_left() {
    assert_eq!(children_of_this_thread().trim(), "");
}

#[test]
fn piped_stdout_is_readable() {
    let mut spec = spec("sh", &["-c", "echo hi"]);
    spec.stdout = Output::Piped;
    let mut child = spawn(&spec).unwrap();
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(out, "hi\n");
}

#[test]
fn output_files_are_created_in_child() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("job.stdout.log");
    let err = dir.path().join("job.stderr.log");
    let mut spec = spec("sh", &["-c", "echo out; echo err >&2"]);
    spec.stdout = Output::File(out.clone());
    spec.stderr = Output::File(err.clone());

    let status = spawn(&spec).unwrap().wait().unwrap();

    assert!(status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), "out\n");
    assert_eq!(fs::read_to_string(&err).unwrap(), "err\n");
    // Only the job's user may read a log.
    for path in [&out, &err] {
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600 & !umask(), "{}", path.display());
    }
}

#[test]
fn shared_log_file_keeps_both_streams() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("job.log");
    fs::write(&log, "stale content longer than the new one\n").unwrap();
    let mut spec = spec("sh", &["-c", "echo out; echo err >&2"]);
    spec.stdout = Output::File(log.clone());
    spec.stderr = Output::File(log.clone());

    let status = spawn(&spec).unwrap().wait().unwrap();

    assert!(status.success());
    assert_eq!(fs::read_to_string(&log).unwrap(), "out\nerr\n");
}

#[test]
fn environment_is_exactly_the_given_one() {
    let mut spec = spec("/usr/bin/env", &[]);
    spec.env = BTreeMap::from([
        ("QJOB_TEST_A".into(), "1".into()),
        ("QJOB_TEST_B".into(), "two words".into()),
    ]);

    let output = stdout_of(spec);

    let mut lines: Vec<&str> = output.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["QJOB_TEST_A=1", "QJOB_TEST_B=two words"]);
}

#[test]
fn cwd_is_applied() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec("pwd", &[]);
    spec.cwd = Some(dir.path().to_path_buf());

    let output = stdout_of(spec);

    assert_eq!(
        Path::new(output.trim_end()),
        dir.path().canonicalize().unwrap()
    );
}

#[test]
fn new_session_makes_child_a_session_leader() {
    let mut spec = spec("sleep", &["30"]);
    spec.new_session = true;
    let mut child = spawn(&spec).unwrap();

    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();

    // Fields after the parenthesised command name start at field 3 (state).
    let after_comm = &stat[stat.rfind(')').unwrap() + 1..];
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let (pgrp, session) = (fields[2], fields[3]);
    assert_eq!(session, child.id().to_string());
    assert_eq!(pgrp, child.id().to_string());
}

#[test]
fn affinity_is_applied() {
    let mut spec = spec("grep", &["Cpus_allowed_list", "/proc/self/status"]);
    spec.cpu_affinity = Some(vec![0]);

    let output = stdout_of(spec);

    assert_eq!(
        output.split_whitespace().collect::<Vec<_>>(),
        ["Cpus_allowed_list:", "0"]
    );
}

#[test]
fn invalid_affinity_is_rejected_before_fork() {
    for cpus in [vec![], vec![0, 1 << 20]] {
        let mut spec = spec("true", &[]);
        spec.cpu_affinity = Some(cpus.clone());

        let error = spawn(&spec).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{cpus:?}");
        assert_no_child_left();
    }
}

#[test]
fn missing_program_is_an_error() {
    let error = spawn(&spec("qjob-no-such-program", &[])).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert_no_child_left();
}

#[test]
fn unwritable_log_directory_is_an_error() {
    if nix::unistd::geteuid().is_root() {
        // Root ignores directory permissions; `credentials_are_dropped` covers this case.
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let mut spec = spec("true", &[]);
    spec.stdout = Output::File(locked.join("job.stdout.log"));

    let error = spawn(&spec).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_no_child_left();
}

#[test]
fn missing_cgroup_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec("true", &[]);
    spec.cgroup_procs = Some(dir.path().join("no-such-cgroup/cgroup.procs"));

    let error = spawn(&spec).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert_no_child_left();
}

#[test]
fn cgroup_procs_receives_zero_and_is_not_inherited() {
    let dir = tempfile::tempdir().unwrap();
    let procs = dir.path().join("cgroup.procs");
    fs::write(&procs, "").unwrap();
    let mut spec = spec("ls", &["/proc/self/fd"]);
    spec.cgroup_procs = Some(procs.clone());

    let output = stdout_of(spec);

    assert_eq!(fs::read_to_string(&procs).unwrap(), "0");
    assert_eq!(output.lines().collect::<Vec<_>>(), ["0", "1", "2", "3"]);
}

#[test]
fn child_has_only_standard_fds() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec("ls", &["/proc/self/fd"]);
    spec.stderr = Output::File(dir.path().join("err.log"));

    let output = stdout_of(spec);

    // fd 3 is the directory `ls` opens to list itself.
    assert_eq!(output.lines().collect::<Vec<_>>(), ["0", "1", "2", "3"]);
}

#[test]
fn child_starts_with_empty_signal_mask() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.log");
    let mut spec = spec("grep", &["SigBlk", "/proc/self/status"]);
    spec.stdout = Output::File(out.clone());
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGTERM);
    let mut previous = SigSet::empty();
    pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&blocked), Some(&mut previous)).unwrap();

    let spawned = spawn(&spec);
    pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&previous), None).unwrap();

    assert!(spawned.unwrap().wait().unwrap().success());
    let output = fs::read_to_string(out).unwrap();
    assert_eq!(
        output.split_whitespace().collect::<Vec<_>>(),
        ["SigBlk:", "0000000000000000"]
    );
}

#[test]
fn pidfd_signals_the_process() {
    let mut child = spawn(&spec("sleep", &["30"])).unwrap();
    let pidfd = pidfd_open(child.id()).unwrap();

    pidfd_send_signal(pidfd.as_fd(), Signal::SIGTERM as i32).unwrap();

    assert_eq!(child.wait().unwrap().signal(), Some(15));
}

#[test]
fn invalid_signal_is_an_error() {
    let mut child = spawn(&spec("sleep", &["30"])).unwrap();
    let pidfd = pidfd_open(child.id()).unwrap();

    let results = [0, -1, 4096].map(|signal| pidfd_send_signal(pidfd.as_fd(), signal));
    child.kill().unwrap();
    child.wait().unwrap();

    for result in results {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
    }
}

#[test]
#[ignore = "requires root"]
fn credentials_are_dropped() {
    // Supplementary group with no meaning on the host; root may set any.
    const EXTRA_GROUP: u32 = 54_321;
    let nobody = nix::unistd::User::from_name("nobody").unwrap().unwrap();
    let (uid, gid) = (nobody.uid.as_raw(), nobody.gid.as_raw());
    // Under /tmp so that `nobody` can reach it whatever TMPDIR says.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    std::os::unix::fs::chown(dir.path(), Some(uid), Some(gid)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let out = dir.path().join("job.stdout.log");
    let err = dir.path().join("job.stderr.log");
    let mut spec = spec(
        "sh",
        &[
            "-c",
            "id -u; id -g; id -G; grep -E '^(Uid|Gid|Groups):' /proc/self/status; pwd",
        ],
    );
    spec.cwd = Some(dir.path().to_path_buf());
    spec.credentials = Some(Credentials {
        uid,
        gid,
        groups: vec![gid, EXTRA_GROUP],
    });
    spec.stdout = Output::File(out.clone());
    spec.stderr = Output::File(err.clone());

    let status = spawn(&spec).unwrap().wait().unwrap();

    assert!(
        status.success(),
        "{status}: {}",
        fs::read_to_string(&err).unwrap()
    );
    let output = fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    // `id -G` implementations order groups differently.
    let sorted_ids = |line: &str| {
        let mut ids: Vec<u32> = line
            .split_whitespace()
            .map(|id| id.parse().unwrap())
            .collect();
        ids.sort_unstable();
        ids
    };
    let mut groups = vec![gid, EXTRA_GROUP];
    groups.sort_unstable();
    assert_eq!(lines[0], uid.to_string());
    assert_eq!(lines[1], gid.to_string());
    assert_eq!(sorted_ids(lines[2]), groups);
    // Real, effective, saved and filesystem IDs all dropped: root cannot be regained.
    assert_eq!(lines[3], format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}"));
    assert_eq!(lines[4], format!("Gid:\t{gid}\t{gid}\t{gid}\t{gid}"));
    assert_eq!(
        sorted_ids(lines[5].strip_prefix("Groups:").unwrap()),
        groups
    );
    assert_eq!(Path::new(lines[6]), dir.path().canonicalize().unwrap());
    for path in [&out, &err] {
        let metadata = fs::metadata(path).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (uid, gid));
    }
}
