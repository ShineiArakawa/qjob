//! `qjob internal inspect`, the helper that looks at a submission's files as its user.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::qjob;
use qjob_daemon::inspect::{Inspection, Inspector, Script, WorkdirFault};

/// The helper's answer for `script` and `workdir`.
fn answer(script: &Path, workdir: Option<&Path>) -> Inspection {
    let mut command = qjob();
    command
        .args(["internal", "inspect", "--script"])
        .arg(script);
    if let Some(dir) = workdir {
        command.arg("--workdir").arg(dir);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn prints_the_script_and_the_workdir_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let script = real.join("job.sh");
    fs::write(&script, "#QJOB --cpus 2\n").unwrap();

    let found = answer(&script, Some(&real));

    assert_eq!(
        found,
        Inspection {
            script: Ok(Script {
                head: "#QJOB --cpus 2\n".into(),
                resolved: script.to_str().unwrap().into(),
            }),
            workdir: Some(Ok(real.to_str().unwrap().into())),
        }
    );
}

#[test]
fn faults_are_answers_not_failures() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("none.sh");
    let found = answer(&missing, Some(&missing));
    assert_eq!(
        found.script,
        Err(format!("Script not found: {}", missing.display()))
    );
    assert_eq!(found.workdir, Some(Err(WorkdirFault::NotFound)));
}

/// The daemon's own way of running the helper reads its answer.
#[test]
fn the_daemon_reads_the_answer_of_the_real_helper() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("-job.sh");
    fs::write(&script, "echo hi\n").unwrap();
    let inspector = Inspector::Helper {
        command: vec![
            env!("CARGO_BIN_EXE_qjob").into(),
            "internal".into(),
            "inspect".into(),
        ],
        drop_privileges: false,
    };
    let found = inspector.inspect("anyone", &script, None).unwrap();
    assert_eq!(found.script.unwrap().head, "echo hi\n");
}

/// Root reads everything; the helper, running as the user, does not.
#[test]
#[ignore = "requires root"]
fn the_helper_sees_only_what_the_user_may() {
    assert!(nix::unistd::geteuid().is_root(), "run as root");
    let dir = tempfile::tempdir().unwrap();
    // The directory is open to all, the script and the private directory only to root.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let script = dir.path().join("job.sh");
    fs::write(&script, "#QJOB --name secret\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o600)).unwrap();
    let private = dir.path().join("private");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    let hidden = private.join("inner");
    fs::create_dir(&hidden).unwrap();

    let as_root = Inspector::InProcess
        .inspect("root", &script, Some(&hidden))
        .unwrap();
    assert!(as_root.script.is_ok());
    assert!(matches!(as_root.workdir, Some(Ok(_))));

    // The build directory may lie under a home that `nobody` cannot enter; a daemon's
    // executable is installed where every user can run it, and so is this copy.
    let exe = dir.path().join("qjob");
    fs::copy(env!("CARGO_BIN_EXE_qjob"), &exe).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let helper = Inspector::Helper {
        command: vec![exe.into(), "internal".into(), "inspect".into()],
        drop_privileges: true,
    };
    let as_nobody = helper.inspect("nobody", &script, Some(&hidden)).unwrap();
    assert_eq!(
        as_nobody.script,
        Err(format!(
            "[Errno 13] Permission denied: '{}'",
            script.display()
        ))
    );
    assert_eq!(as_nobody.workdir, Some(Err(WorkdirFault::NotFound)));
}
