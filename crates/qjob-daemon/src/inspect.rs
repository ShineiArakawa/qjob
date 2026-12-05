//! Looking at a submission's script and working directory as the submitting user.
//!
//! The daemon runs as root, which may read and resolve what the user may not: asked for a path
//! in someone else's private directory, it would tell whether the path exists, what a link
//! there points to and what `#QJOB` lines a script holds. A daemon that switches users therefore
//! leaves the file system to a helper process that runs as the user ([`Inspector::Helper`]).
//!
//! The helper's answer is the user's word, not the daemon's: its process belongs to the user,
//! who can make it say anything. Nothing may rely on it beyond what the user could have
//! submitted directly.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use qjob_core::directive::{script_not_found, script_read_error};
use qjob_spawn::{Credentials, Output, SpawnSpec, spawn};
use serde::{Deserialize, Serialize};

use crate::jobenv::{find_user, kill_group, lookup_user, observe};
use crate::logs::open_guarded;

/// Most of a script that is read; `#QJOB` lines sit in its leading block.
const SCRIPT_HEAD_BYTES: u64 = 1 << 20;
/// How long the helper may take, e.g. on a network file system that hangs.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
/// Most output of the helper that is read: a head of control characters grows sixfold in JSON.
const HELPER_OUTPUT_LIMIT: usize = 8 << 20;

/// What a submission's files look like to its user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inspection {
    /// The script, or the `detail` of the 404 that explains why it cannot be read.
    pub script: Result<Script, String>,
    /// The resolved working directory, when one was given.
    pub workdir: Option<Result<String, WorkdirFault>>,
}

/// A script that could be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    /// The first [`SCRIPT_HEAD_BYTES`] of the file; bytes that are not UTF-8 are U+FFFD.
    pub head: String,
    /// The path with symbolic links resolved.
    pub resolved: String,
}

/// Why a working directory cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkdirFault {
    /// It does not exist, or the user may not reach it.
    NotFound,
    /// It is not a directory.
    NotADirectory,
}

/// Why an inspection gave no answer.
#[derive(Debug, thiserror::Error)]
pub enum InspectError {
    /// The submitting user has no OS account to run the helper as.
    #[error("no such user: {0:?}")]
    NoAccount(String),
    /// The helper could not be run or did not answer.
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

/// How a submission's files are looked at.
#[derive(Clone, Debug)]
pub enum Inspector {
    /// In the daemon's process: a daemon that does not switch users runs every job as itself.
    InProcess,
    /// In a helper process, `command --script=<path> [--workdir=<path>]`, which prints an
    /// [`Inspection`] as JSON.
    Helper {
        /// The command, normally `qjob internal inspect`.
        command: Vec<OsString>,
        /// Whether the helper runs as the submitting user; requires root.
        drop_privileges: bool,
    },
}

impl Inspector {
    /// `[current executable, "internal", "inspect"]`.
    ///
    /// # Errors
    ///
    /// Returns an error if the path of the running executable cannot be read.
    pub fn default_command() -> io::Result<Vec<OsString>> {
        Ok(vec![
            std::env::current_exe()?.into_os_string(),
            "internal".into(),
            "inspect".into(),
        ])
    }

    /// Looks at `script` and `workdir` for `user`. Blocking.
    ///
    /// # Errors
    ///
    /// [`InspectError::NoAccount`] when the helper is to run as a user who has no account,
    /// [`InspectError::Failed`] when the helper cannot be started, fails, takes over ten
    /// seconds or prints something else than an [`Inspection`].
    pub fn inspect(
        &self,
        user: &str,
        script: &Path,
        workdir: Option<&Path>,
    ) -> Result<Inspection, InspectError> {
        match self {
            Self::InProcess => Ok(inspect(script, workdir)),
            Self::Helper {
                command,
                drop_privileges,
            } => {
                let credentials = if *drop_privileges {
                    Some(credentials_of(user)?)
                } else {
                    None
                };
                Ok(run_helper(
                    command,
                    credentials,
                    script,
                    workdir,
                    HELPER_TIMEOUT,
                )?)
            }
        }
    }
}

fn credentials_of(user: &str) -> Result<Credentials, InspectError> {
    let known = find_user(user)
        .with_context(|| format!("looking up user {user:?}"))?
        .is_some();
    if !known {
        return Err(InspectError::NoAccount(user.to_owned()));
    }
    let info = lookup_user(user)?;
    Ok(Credentials {
        uid: info.uid,
        gid: info.gid,
        groups: info.groups,
    })
}

/// Runs the helper and reads its answer.
///
/// The helper gets an empty environment and the root directory, leads its own session and is
/// killed with everything it started once it has answered or `timeout` has passed.
fn run_helper(
    command: &[OsString],
    credentials: Option<Credentials>,
    script: &Path,
    workdir: Option<&Path>,
    timeout: Duration,
) -> anyhow::Result<Inspection> {
    let (program, fixed) = command
        .split_first()
        .ok_or_else(|| anyhow!("the inspection command is empty"))?;
    let option = |name: &str, path: &Path| {
        let mut arg = OsString::from(name);
        arg.push(path);
        arg
    };
    let mut args = fixed.to_vec();
    args.push(option("--script=", script));
    args.extend(workdir.map(|dir| option("--workdir=", dir)));
    let spec = SpawnSpec {
        program: program.clone(),
        args,
        env: std::collections::BTreeMap::new(),
        cwd: Some("/".into()),
        cgroup_procs: None,
        new_session: true,
        cpu_affinity: None,
        credentials,
        stdout: Output::Piped,
        stderr: Output::Null,
    };
    let mut child = spawn(&spec).context("starting the inspection helper")?;
    let output = observe(&mut child, Instant::now() + timeout, HELPER_OUTPUT_LIMIT);
    kill_group(&child);
    let status = child.wait().context("waiting for the inspection helper")?;
    let output =
        output.ok_or_else(|| anyhow!("the inspection helper timed out or said too much"))?;
    if !status.success() {
        return Err(anyhow!("the inspection helper failed: {status}"));
    }
    serde_json::from_slice(&output).context("reading the inspection helper's answer")
}

/// Looks at `script` and `workdir` with the identity of this process.
#[must_use]
pub fn inspect(script: &Path, workdir: Option<&Path>) -> Inspection {
    let script = read_script_head(script).map(|head| Script {
        head,
        resolved: script
            .canonicalize()
            .unwrap_or_else(|_| script.to_path_buf())
            .to_string_lossy()
            .into_owned(),
    });
    let workdir = workdir.map(|dir| match dir.canonicalize() {
        Ok(resolved) if resolved.is_dir() => Ok(resolved.to_string_lossy().into_owned()),
        Ok(_) => Err(WorkdirFault::NotADirectory),
        Err(_) => Err(WorkdirFault::NotFound),
    });
    Inspection { script, workdir }
}

fn not_regular(path: &Path) -> String {
    format!("Script is not a regular file: {}", path.display())
}

/// Reads the head of the script at `path`; the error is the `detail` for the user.
///
/// The open never blocks and only a regular file is read, so a FIFO or a device cannot pin a
/// thread or fill memory. Symbolic links are followed. Errors read like `parse_script`'s.
fn read_script_head(path: &Path) -> Result<String, String> {
    let read_error = |error: &io::Error| script_read_error(path, error).to_string();
    let file = match open_guarded(path, true) {
        Ok(file) => file,
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(nix::libc::ENOENT | nix::libc::ENOTDIR)
            ) =>
        {
            return Err(script_not_found(path).to_string());
        }
        // Opening a socket fails with ENXIO; it is a non-regular file like a FIFO.
        Err(e) if e.raw_os_error() == Some(nix::libc::ENXIO) => return Err(not_regular(path)),
        Err(e) => return Err(read_error(&e)),
    };
    let meta = file.metadata().map_err(|e| read_error(&e))?;
    if meta.is_dir() {
        return Err(read_error(&io::Error::from_raw_os_error(nix::libc::EISDIR)));
    }
    if !meta.is_file() {
        return Err(not_regular(path));
    }
    let mut head = Vec::new();
    (&file)
        .take(SCRIPT_HEAD_BYTES)
        .read_to_end(&mut head)
        .map_err(|e| read_error(&e))?;
    Ok(String::from_utf8_lossy(&head).into_owned())
}

/// `qjob internal inspect`: prints the [`Inspection`] of `script` and `workdir` as JSON.
pub fn run(script: &Path, workdir: Option<&Path>) -> ExitCode {
    let answer = serde_json::to_vec(&inspect(script, workdir));
    let written = answer
        .map_err(io::Error::other)
        .and_then(|json| io::stdout().lock().write_all(&json));
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    use super::*;

    fn script_in(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("job.sh");
        fs::write(&path, text).unwrap();
        path
    }

    /// An executable that answers like the helper with `body`, a shell script.
    fn helper(dir: &Path, body: &str) -> Vec<OsString> {
        let path = dir.join("helper");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        vec![path.into_os_string()]
    }

    fn ask(
        command: Vec<OsString>,
        script: &str,
        workdir: Option<&str>,
    ) -> anyhow::Result<Inspection> {
        let inspector = Inspector::Helper {
            command,
            drop_privileges: false,
        };
        inspector
            .inspect(
                "nobody-in-particular",
                Path::new(script),
                workdir.map(Path::new),
            )
            .map_err(|error| match error {
                InspectError::Failed(error) => error,
                InspectError::NoAccount(user) => anyhow!("no account: {user}"),
            })
    }

    #[test]
    fn script_head_and_resolved_path() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        let script = script_in(&real, "#QJOB --cpus 2\necho hi\n");
        let link = real.join("link.sh");
        symlink(&script, &link).unwrap();

        let found = inspect(&link, None);

        assert_eq!(
            found.script,
            Ok(Script {
                head: "#QJOB --cpus 2\necho hi\n".into(),
                resolved: script.to_str().unwrap().into(),
            })
        );
        assert_eq!(found.workdir, None);
    }

    #[test]
    fn only_the_head_of_a_long_script_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let limit = usize::try_from(SCRIPT_HEAD_BYTES).unwrap();
        let script = script_in(dir.path(), &"x".repeat(limit + 10));
        let head = inspect(&script, None).script.unwrap().head;
        assert_eq!(head.len(), limit);
    }

    #[test]
    fn unreadable_scripts_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.sh");
        assert_eq!(
            inspect(&missing, None).script,
            Err(format!("Script not found: {}", missing.display()))
        );
        assert_eq!(
            inspect(dir.path(), None).script,
            Err(format!(
                "[Errno 21] Is a directory: '{}'",
                dir.path().display()
            ))
        );
        let fifo = dir.path().join("fifo");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        assert_eq!(
            inspect(&fifo, None).script,
            Err(format!("Script is not a regular file: {}", fifo.display()))
        );
    }

    #[test]
    fn workdir_is_resolved_or_faulted() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        let script = script_in(&real, "echo hi\n");
        let link = real.join("there");
        symlink(&real, &link).unwrap();

        let at = |workdir: &Path| inspect(&script, Some(workdir)).workdir.unwrap();
        assert_eq!(at(&link), Ok(real.to_str().unwrap().to_owned()));
        assert_eq!(at(&real.join("none")), Err(WorkdirFault::NotFound));
        assert_eq!(at(&script), Err(WorkdirFault::NotADirectory));
    }

    #[test]
    fn inspection_survives_json() {
        let all = Inspection {
            script: Ok(Script {
                head: "#QJOB --name 'a\u{1b}b'\n".into(),
                resolved: "/s".into(),
            }),
            workdir: Some(Err(WorkdirFault::NotADirectory)),
        };
        let none = Inspection {
            script: Err("Script not found: /s".into()),
            workdir: None,
        };
        for inspection in [all, none] {
            let json = serde_json::to_vec(&inspection).unwrap();
            assert_eq!(
                serde_json::from_slice::<Inspection>(&json).unwrap(),
                inspection
            );
        }
    }

    #[test]
    fn helper_is_given_the_paths_and_its_answer_is_read() {
        let dir = tempfile::tempdir().unwrap();
        // The answer carries the arguments back, each on its own line of the head.
        let command = helper(
            dir.path(),
            r#"printf '{"script":{"Ok":{"head":"%s\\n%s\\n","resolved":"/r"}},"workdir":{"Ok":"/w"}}' "$1" "$2""#,
        );
        let found = ask(command, "/a b/job.sh", Some("/w d")).unwrap();
        assert_eq!(
            found.script.unwrap().head,
            "--script=/a b/job.sh\n--workdir=/w d\n"
        );
        assert_eq!(found.workdir, Some(Ok("/w".into())));
    }

    #[test]
    fn helper_has_an_empty_environment_and_the_root_directory() {
        let dir = tempfile::tempdir().unwrap();
        let command = helper(
            dir.path(),
            r#"printf '{"script":{"Err":"%s %s"},"workdir":null}' "$(/usr/bin/env | /usr/bin/wc -l)" "$(pwd)""#,
        );
        // A shell sets PWD (and dash nothing else) by itself.
        let detail = ask(command, "/s", None).unwrap().script.unwrap_err();
        let (count, cwd) = detail.split_once(' ').unwrap();
        assert!(count.parse::<u32>().unwrap() <= 3, "{detail}");
        assert_eq!(cwd, "/");
    }

    #[test]
    fn failing_helpers_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let failed = ask(helper(dir.path(), "exit 3"), "/s", None).unwrap_err();
        assert!(failed.to_string().contains("failed"), "{failed:#}");
        let garbage = ask(helper(dir.path(), "echo nonsense"), "/s", None).unwrap_err();
        assert!(format!("{garbage:#}").contains("answer"), "{garbage:#}");
        let missing = ask(vec![dir.path().join("none").into()], "/s", None).unwrap_err();
        assert!(format!("{missing:#}").contains("starting"), "{missing:#}");
        assert!(ask(Vec::new(), "/s", None).is_err());
    }

    #[test]
    fn slow_helpers_are_killed() {
        let dir = tempfile::tempdir().unwrap();
        let command = helper(dir.path(), "/usr/bin/sleep 60");
        let started = Instant::now();
        let outcome = run_helper(
            &command,
            None,
            Path::new("/s"),
            None,
            Duration::from_millis(200),
        );
        assert!(outcome.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn helper_as_an_unknown_user_is_refused() {
        let inspector = Inspector::Helper {
            command: vec!["/bin/true".into()],
            drop_privileges: true,
        };
        let refused = inspector
            .inspect("no-such-user-qjob-test", Path::new("/s"), None)
            .unwrap_err();
        assert!(
            matches!(refused, InspectError::NoAccount(user) if user == "no-such-user-qjob-test")
        );
    }

    #[test]
    fn default_command_runs_this_executable() {
        let command = Inspector::default_command().unwrap();
        assert_eq!(
            command[0],
            std::env::current_exe().unwrap().into_os_string()
        );
        assert_eq!(command[1..], ["internal", "inspect"]);
    }
}
