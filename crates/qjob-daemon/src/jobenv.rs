//! The job's identity, `PATH`, environment variables and log file names.
//!
//! The daemon runs as root, so this module decides what a job may see of it: the environment
//! is rebuilt from scratch, and the `PATH` probe starts the user's login shell directly instead
//! of going through PAM, which would open (and later close) a logind session.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CString, OsString};
use std::io::Read;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Gid, Pid, User, getgrouplist};
use qjob_spawn::{Credentials, Output, SpawnSpec, spawn};

/// A user as the password and group databases describe it.
#[derive(Clone, Debug)]
pub struct UserInfo {
    /// Login name.
    pub name: String,
    /// User ID.
    pub uid: u32,
    /// Primary group ID.
    pub gid: u32,
    /// Every group ID the user belongs to, the primary group included.
    pub groups: Vec<u32>,
    /// Home directory.
    pub home: PathBuf,
    /// Login shell; `/bin/sh` when the database has none.
    pub shell: PathBuf,
}

/// Looks `name` up in the password and group databases.
///
/// This is a blocking NSS call, so async callers wrap it in `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// Fails when `name` is empty or contains `/` or NUL (checked before NSS is consulted), when the
/// user does not exist, or when the lookup itself fails.
pub fn lookup_user(name: &str) -> anyhow::Result<UserInfo> {
    if name.is_empty() || name.contains(['/', '\0']) {
        bail!("invalid user name {name:?}");
    }
    let user = User::from_name(name)
        .with_context(|| format!("looking up user {name:?}"))?
        .with_context(|| format!("no such user: {name:?}"))?;
    let c_name = CString::new(name)?;
    let groups = getgrouplist(&c_name, user.gid)
        .with_context(|| format!("listing the groups of {name:?}"))?
        .into_iter()
        .map(Gid::as_raw)
        .collect();
    let shell = if user.shell.as_os_str().is_empty() {
        PathBuf::from("/bin/sh")
    } else {
        user.shell
    };
    Ok(UserInfo {
        name: user.name,
        uid: user.uid.as_raw(),
        gid: user.gid.as_raw(),
        groups,
        home: user.dir,
        shell,
    })
}

/// `PATH` used when neither the login shell nor `/etc/login.defs` provides one.
pub const FALLBACK_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin";

/// Variables of the daemon's environment that never reach a job, by exact name.
pub const DAEMON_ONLY_ENV: &[&str] = &[
    // systemd service manager state
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "NOTIFY_SOCKET",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "LISTEN_PID",
    "MAINPID",
    "MANAGERPID",
    "SYSTEMD_EXEC_PID",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "RUNTIME_DIRECTORY",
    "STATE_DIRECTORY",
    "CACHE_DIRECTORY",
    "LOGS_DIRECTORY",
    "CONFIGURATION_DIRECTORY",
    // session state of whoever started the daemon
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_ID",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_CLASS",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSH_AUTH_SOCK",
    "SSH_CONNECTION",
    "SSH_CLIENT",
    "SSH_TTY",
    "SUDO_USER",
    "SUDO_UID",
    "SUDO_GID",
    "SUDO_COMMAND",
    "MAIL",
    "PWD",
    "OLDPWD",
    "_",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TEMPDIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "KRB5CCNAME",
    // interpreters the daemon itself might have been started from
    "VIRTUAL_ENV",
    "VIRTUAL_ENV_PROMPT",
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONEXECUTABLE",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "CONDA_SHLVL",
    "CONDA_EXE",
    "CONDA_PYTHON_EXE",
    "CONDA_PROMPT_MODIFIER",
    "_CE_CONDA",
    "_CE_M",
    "LD_PRELOAD",
    // daemon configuration
    "QJOB_DB_URL",
    "QJOB_DB_POOL_ENABLED",
    "QJOB_DB_POOL_SIZE",
    "QJOB_DB_MAX_OVERFLOW",
    "QJOB_ADMIN_USERS",
    "QJOB_TOKEN_PATH",
    "QJOB_JOB_PATH",
    "QJOB_STATE_DIR",
    "QJOB_JOB_CGROUP",
    "QJOB_TLS_CERT",
    "QJOB_TLS_KEY",
    "QJOB_CA_CERT",
    "QJOB_API_URL",
];

/// Prefixes of the daemon's variables that never reach a job.
///
/// `QJOB_` drops every present and future daemon setting; the job's own `QJOB_*` metadata is
/// added after the stripping.
pub const DAEMON_ONLY_PREFIXES: &[&str] = &["XDG_", "SSH_", "QJOB_"];

const PROBE_MARKER: &str = "__QJOB_PATH__=";
const PROBE_COMMAND: &str = "printf '\\n__QJOB_PATH__=%s\\n' \"$PATH\"";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Most output of the probe that is read; the rest is never looked at.
const PROBE_OUTPUT_LIMIT: usize = 64 * 1024;
/// How long the fallback `PATH` stands in for a probe that failed.
const FAILED_PROBE_TTL: Duration = Duration::from_secs(60);
const LOGIN_DEFS: &str = "/etc/login.defs";
/// Shells that cannot run the probe command.
const NON_LOGIN_SHELLS: &[&str] = &["nologin", "false", "true", "sync"];

/// Resolved `PATH` of a user and how long to trust it.
enum Cached {
    Final(String),
    Until(String, Instant),
}

/// Decides the `PATH` and the environment of jobs.
pub struct JobEnv {
    job_path: Option<String>,
    drop_privileges: bool,
    login_defs: PathBuf,
    probe_timeout: Duration,
    cache: Mutex<HashMap<String, Cached>>,
    /// Held across a probe so concurrent launches for one user probe once.
    probing: tokio::sync::Mutex<()>,
}

impl JobEnv {
    /// Creates the resolver.
    ///
    /// `job_path` is `QJOB_JOB_PATH`; `drop_privileges` makes the probe run as the job's user.
    #[must_use]
    pub fn new(job_path: Option<String>, drop_privileges: bool) -> Self {
        Self::with_settings(job_path, drop_privileges, LOGIN_DEFS.into(), PROBE_TIMEOUT)
    }

    fn with_settings(
        job_path: Option<String>,
        drop_privileges: bool,
        login_defs: PathBuf,
        probe_timeout: Duration,
    ) -> Self {
        Self {
            job_path: job_path.filter(|path| !path.is_empty()),
            drop_privileges,
            login_defs,
            probe_timeout,
            cache: Mutex::new(HashMap::new()),
            probing: tokio::sync::Mutex::new(()),
        }
    }

    /// Returns the `PATH` of `user`'s jobs.
    ///
    /// Order: `QJOB_JOB_PATH`, the login shell, `/etc/login.defs`, [`FALLBACK_PATH`]; the user's
    /// existing `~/bin` and `~/.local/bin` go in front of the last three. A probe result is
    /// kept for the daemon's lifetime; the fallback after a failed probe only for a minute.
    pub async fn path_for(&self, user: &UserInfo) -> String {
        if let Some(path) = &self.job_path {
            return path.clone();
        }
        if let Some(path) = self.cached(&user.name) {
            return path;
        }
        let _guard = self.probing.lock().await;
        if let Some(path) = self.cached(&user.name) {
            return path;
        }

        let defaults = login_defs_path(&self.login_defs, &user.name)
            .unwrap_or_else(|| FALLBACK_PATH.to_owned());
        let (path, entry): (String, fn(String) -> Cached) = if can_probe(&user.shell) {
            let probe = {
                let user = user.clone();
                let defaults = defaults.clone();
                let spec = self.probe_spec(&user, &defaults);
                let timeout = self.probe_timeout;
                tokio::task::spawn_blocking(move || run_probe(&spec, timeout))
                    .await
                    .ok()
                    .flatten()
            };
            match probe {
                Some(path) => (path, Cached::Final),
                None => (defaults, |path| {
                    Cached::Until(path, Instant::now() + FAILED_PROBE_TTL)
                }),
            }
        } else {
            (defaults, Cached::Final)
        };
        let path = prepend_user_bin_dirs(&path, &user.home);
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(user.name.clone(), entry(path.clone()));
        path
    }

    fn cached(&self, name: &str) -> Option<String> {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match cache.get(name)? {
            Cached::Final(path) => Some(path.clone()),
            Cached::Until(path, until) if Instant::now() < *until => Some(path.clone()),
            Cached::Until(..) => None,
        }
    }

    fn probe_spec(&self, user: &UserInfo, path: &str) -> SpawnSpec {
        let env = [
            ("HOME", user.home.as_os_str().to_owned()),
            ("USER", OsString::from(&user.name)),
            ("LOGNAME", OsString::from(&user.name)),
            ("SHELL", user.shell.as_os_str().to_owned()),
            ("TERM", OsString::from("dumb")),
            ("PATH", OsString::from(path)),
        ]
        .into_iter()
        .map(|(key, value)| (OsString::from(key), value))
        .collect();
        SpawnSpec {
            program: user.shell.clone().into_os_string(),
            args: vec!["-l".into(), "-c".into(), PROBE_COMMAND.into()],
            env,
            cwd: Some(if user.home.is_dir() {
                user.home.clone()
            } else {
                "/".into()
            }),
            cgroup_procs: None,
            new_session: true,
            cpu_affinity: None,
            credentials: self.drop_privileges.then(|| Credentials {
                uid: user.uid,
                gid: user.gid,
                groups: user.groups.clone(),
            }),
            stdout: Output::Piped,
            stderr: Output::Null,
        }
    }

    /// Builds exactly the environment a job gets; nothing else is inherited.
    ///
    /// `base` is the daemon's environment. Daemon and session variables are dropped, then the
    /// user's identity, `path`, the GPU variables and the job's `QJOB_*` metadata are set.
    #[must_use]
    pub fn build(
        &self,
        base: impl Iterator<Item = (String, String)>,
        user: &UserInfo,
        path: &str,
        job_id: &str,
        job_name: Option<&str>,
        gpus: &[u32],
    ) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = base
            .filter(|(key, _)| {
                !DAEMON_ONLY_ENV.contains(&key.as_str())
                    && !DAEMON_ONLY_PREFIXES
                        .iter()
                        .any(|prefix| key.starts_with(prefix))
            })
            .collect();
        env.insert("HOME".into(), user.home.to_string_lossy().into_owned());
        env.insert("USER".into(), user.name.clone());
        env.insert("LOGNAME".into(), user.name.clone());
        env.insert("SHELL".into(), user.shell.to_string_lossy().into_owned());
        env.insert("PATH".into(), path.to_owned());
        let gpus: Vec<String> = gpus.iter().map(u32::to_string).collect();
        env.insert("CUDA_VISIBLE_DEVICES".into(), gpus.join(","));
        env.entry("CUDA_DEVICE_ORDER".into())
            .or_insert_with(|| "PCI_BUS_ID".into());
        env.insert("QJOB_JOB_ID".into(), job_id.to_owned());
        env.insert(
            "QJOB_JOB_NAME".into(),
            job_name.unwrap_or_default().to_owned(),
        );
        env.insert("QJOB_USER".into(), user.name.clone());
        env
    }
}

/// Whether `shell` is an absolute path to something that can run the probe.
fn can_probe(shell: &Path) -> bool {
    shell.is_absolute()
        && !shell
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| NON_LOGIN_SHELLS.contains(&name))
}

/// Runs the probe and returns the `PATH` it reported, or `None` on any failure.
///
/// Blocking. The shell leads its own session; whenever it has to be abandoned its whole process
/// group is killed and the shell is reaped.
fn run_probe(spec: &SpawnSpec, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut child = spawn(spec).ok()?;
    let output = read_limited(&mut child, deadline);
    let status = output
        .as_ref()
        .and_then(|_| wait_until(&mut child, deadline));
    if status.is_none() {
        kill_group(&child);
        let _ = child.wait();
    }
    if !status?.success() {
        return None;
    }
    parse_probe_output(&output?)
}

/// Reads the shell's stdout up to EOF, [`PROBE_OUTPUT_LIMIT`] bytes or `deadline`.
///
/// Returns `None` when the limit or the deadline was hit first.
fn read_limited(child: &mut Child, deadline: Instant) -> Option<Vec<u8>> {
    let mut stdout = child.stdout.take()?;
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX);
        let mut fds = [PollFd::new(stdout.as_fd(), PollFlags::POLLIN)];
        if poll(&mut fds, timeout).ok()? == 0 {
            return None;
        }
        let read = stdout.read(&mut buffer).ok()?;
        if read == 0 {
            return Some(data);
        }
        data.extend_from_slice(&buffer[..read]);
        if data.len() > PROBE_OUTPUT_LIMIT {
            return None;
        }
    }
}

/// Waits for the shell to exit, giving up at `deadline`.
fn wait_until(child: &mut Child, deadline: Instant) -> Option<std::process::ExitStatus> {
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Sends SIGKILL to the process group led by the (unreaped) shell.
fn kill_group(child: &Child) {
    if let Some(pid) = i32::try_from(child.id()).ok().filter(|pid| *pid > 1) {
        let _ = kill(Pid::from_raw(-pid), Signal::SIGKILL);
    }
}

/// Takes the value of the last marker line; rejects empty values and NULs.
fn parse_probe_output(output: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?;
    let value = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(PROBE_MARKER))?
        .trim();
    (!value.is_empty() && !value.contains('\0')).then(|| value.to_owned())
}

/// Reads `ENV_SUPATH` (for root) or `ENV_PATH` from a `login.defs` file.
fn login_defs_path(file: &Path, username: &str) -> Option<String> {
    let key = if username == "root" {
        "ENV_SUPATH"
    } else {
        "ENV_PATH"
    };
    std::fs::read_to_string(file)
        .ok()?
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix(key)?;
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let value = rest.trim();
            let value = value.strip_prefix("PATH=").unwrap_or(value).trim();
            (!value.is_empty()).then(|| value.to_owned())
        })
}

/// Puts the existing `~/.local/bin` and `~/bin` in front of `path`, unless already listed.
fn prepend_user_bin_dirs(path: &str, home: &Path) -> String {
    let mut entries: Vec<String> = path.split(':').map(str::to_owned).collect();
    for candidate in [home.join("bin"), home.join(".local").join("bin")] {
        let candidate_str = candidate.to_string_lossy().into_owned();
        if !entries.contains(&candidate_str) && candidate.is_dir() {
            entries.insert(0, candidate_str);
        }
    }
    entries.join(":")
}

/// Returns the stdout and stderr log paths, next to the script with symlinks resolved.
#[must_use]
pub fn log_paths(script: &Path, job_id: &str) -> (PathBuf, PathBuf) {
    let script = script.canonicalize().unwrap_or_else(|_| {
        match (script.parent().map(Path::canonicalize), script.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name),
            _ => script.to_path_buf(),
        }
    });
    let name = script.file_name().unwrap_or_default();
    let log = |stream: &str| {
        let mut file = name.to_os_string();
        file.push(format!(".{job_id}.{stream}.log"));
        script.with_file_name(file)
    };
    (log("stdout"), log("stderr"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use nix::sys::signal::kill;
    use nix::unistd::{Pid, User, getuid};

    use super::*;

    fn pairs(items: &[(&str, &str)]) -> std::vec::IntoIter<(String, String)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn user(home: &Path, shell: &str) -> UserInfo {
        UserInfo {
            name: "alice".into(),
            uid: 1000,
            gid: 1000,
            groups: vec![1000],
            home: home.to_path_buf(),
            shell: shell.into(),
        }
    }

    fn env_with(user: &UserInfo, base: &[(&str, &str)], gpus: &[u32]) -> BTreeMap<String, String> {
        JobEnv::new(None, false).build(pairs(base), user, "/job/bin", "abc123", Some("train"), gpus)
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn defs_file(dir: &Path, content: &str) -> PathBuf {
        let path = dir.join("login.defs");
        fs::write(&path, content).unwrap();
        path
    }

    fn probing(dir: &Path, timeout: Duration) -> JobEnv {
        JobEnv::with_settings(
            None,
            false,
            defs_file(dir, "ENV_PATH PATH=/defs/bin\n"),
            timeout,
        )
    }

    fn pid_exists(pid: i32) -> bool {
        kill(Pid::from_raw(pid), None).is_ok()
    }

    fn pid_in(file: &Path) -> i32 {
        fs::read_to_string(file).unwrap().trim().parse().unwrap()
    }

    mod build_env {
        use super::*;

        #[test]
        fn cuda_visible_devices_set_from_gpus() {
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &[], &[0, 1]);
            assert_eq!(env["CUDA_VISIBLE_DEVICES"], "0,1");
        }

        #[test]
        fn cuda_visible_devices_empty_when_no_gpus() {
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &[], &[]);
            assert_eq!(env["CUDA_VISIBLE_DEVICES"], "");
        }

        #[test]
        fn cuda_device_order_defaults_to_pci_bus_id() {
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &[], &[]);
            assert_eq!(env["CUDA_DEVICE_ORDER"], "PCI_BUS_ID");
        }

        #[test]
        fn cuda_device_order_set_by_the_daemon_is_kept() {
            let base = [("CUDA_DEVICE_ORDER", "FASTEST_FIRST")];
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &base, &[]);
            assert_eq!(env["CUDA_DEVICE_ORDER"], "FASTEST_FIRST");
        }

        #[test]
        fn qjob_metadata_is_set() {
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &[], &[]);
            assert_eq!(env["QJOB_JOB_ID"], "abc123");
            assert_eq!(env["QJOB_USER"], "alice");
            assert_eq!(env["QJOB_JOB_NAME"], "train");
        }

        #[test]
        fn unnamed_job_gets_an_empty_name() {
            let u = user(Path::new("/h"), "/bin/sh");
            let env = JobEnv::new(None, false).build(pairs(&[]), &u, "/p", "id", None, &[]);
            assert_eq!(env["QJOB_JOB_NAME"], "");
        }

        #[test]
        fn inherits_existing_env() {
            let env = env_with(
                &user(Path::new("/h"), "/bin/sh"),
                &[("MY_CUSTOM_VAR", "hello")],
                &[],
            );
            assert_eq!(env["MY_CUSTOM_VAR"], "hello");
        }

        #[test]
        fn user_identity_replaces_daemon_identity() {
            let base = [
                ("HOME", "/root"),
                ("USER", "root"),
                ("LOGNAME", "root"),
                ("SHELL", "/bin/zsh"),
            ];
            let env = env_with(&user(Path::new("/home/alice"), "/bin/bash"), &base, &[]);
            assert_eq!(env["HOME"], "/home/alice");
            assert_eq!(env["USER"], "alice");
            assert_eq!(env["LOGNAME"], "alice");
            assert_eq!(env["SHELL"], "/bin/bash");
        }

        #[test]
        fn path_is_not_inherited_from_the_daemon() {
            let env = env_with(
                &user(Path::new("/h"), "/bin/sh"),
                &[("PATH", "/opt/systemd-only")],
                &[],
            );
            assert_eq!(env["PATH"], "/job/bin");
        }

        #[test]
        fn daemon_only_variables_are_dropped() {
            let base = [
                ("INVOCATION_ID", "unit"),
                ("VIRTUAL_ENV", "/opt/qjob/.venv"),
                ("QJOB_DB_URL", "postgresql://user:secret@localhost/qjob"),
                ("LANG", "C.UTF-8"),
            ];
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &base, &[]);
            assert!(!env.contains_key("INVOCATION_ID"));
            assert!(!env.contains_key("VIRTUAL_ENV"));
            assert!(!env.contains_key("QJOB_DB_URL"));
            assert_eq!(env["LANG"], "C.UTF-8");
        }

        #[test]
        fn session_variables_are_stripped() {
            let stripped = [
                "TMPDIR",
                "TMP",
                "TEMP",
                "TEMPDIR",
                "XDG_RUNTIME_DIR",
                "XDG_CACHE_HOME",
                "SSH_AUTH_SOCK",
                "SSH_ORIGINAL_COMMAND",
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XAUTHORITY",
                "TMUX",
                "KRB5CCNAME",
                "NOTIFY_SOCKET",
                "QJOB_DB_URL",
                "QJOB_STATE_DIR",
                "QJOB_JOB_CGROUP",
                "QJOB_TLS_KEY",
                "QJOB_TLS_CERT",
                "QJOB_CA_CERT",
            ];
            let mut base: Vec<(&str, &str)> = stripped.iter().map(|k| (*k, "x")).collect();
            base.extend([("LANG", "C.UTF-8"), ("HTTP_PROXY", "http://proxy")]);
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &base, &[]);
            for name in stripped {
                assert!(!env.contains_key(name), "{name} leaked");
            }
            assert_eq!(env["LANG"], "C.UTF-8");
            assert_eq!(env["HTTP_PROXY"], "http://proxy");
        }

        #[test]
        fn qjob_prefix_is_stripped() {
            let base = [
                ("QJOB_FUTURE_SECRET", "s3cret"),
                ("QJOB_JOB_ID", "daemon-value"),
            ];
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &base, &[]);
            assert!(!env.contains_key("QJOB_FUTURE_SECRET"));
            assert_eq!(env["QJOB_JOB_ID"], "abc123");
        }
    }

    mod lookup {
        use super::*;

        #[test]
        fn current_user_is_found_with_groups() {
            let me = User::from_uid(getuid()).unwrap().unwrap();
            let info = lookup_user(&me.name).unwrap();
            assert_eq!(info.uid, me.uid.as_raw());
            assert_eq!(info.gid, me.gid.as_raw());
            assert!(info.groups.contains(&info.gid));
            assert!(!info.shell.as_os_str().is_empty());
        }

        #[test]
        fn unknown_user_is_an_error() {
            assert!(lookup_user("no-such-user-for-qjob-tests").is_err());
        }

        #[test]
        fn malformed_names_are_refused() {
            for name in ["", "a/b", "a\0b", "../root"] {
                assert!(lookup_user(name).is_err(), "{name:?}");
            }
        }
    }

    mod user_path {
        use super::*;

        #[test]
        fn qjob_job_path_overrides_the_resolved_path() {
            let u = user(Path::new("/h"), "/bin/sh");
            let env = JobEnv::new(Some("/opt/pinned/bin:/usr/bin".into()), false);
            let path = tokio_test(env.path_for(&u));
            assert_eq!(path, "/opt/pinned/bin:/usr/bin");
        }

        #[test]
        fn login_defs_path_is_read() {
            let dir = tempfile::tempdir().unwrap();
            let file = defs_file(
                dir.path(),
                "# ENV_PATH PATH=/commented\nENV_SUPATH PATH=/root/bin\nENV_PATH\tPATH=/usr/bin:/bin\n",
            );
            assert_eq!(
                login_defs_path(&file, "alice").as_deref(),
                Some("/usr/bin:/bin")
            );
            assert_eq!(login_defs_path(&file, "root").as_deref(), Some("/root/bin"));
            assert_eq!(login_defs_path(&dir.path().join("missing"), "alice"), None);
        }

        #[test]
        fn user_bin_dirs_are_prepended_when_present() {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("bin")).unwrap();
            fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
            let home = dir.path().display();
            assert_eq!(
                prepend_user_bin_dirs("/usr/bin", dir.path()),
                format!("{home}/.local/bin:{home}/bin:/usr/bin")
            );
        }

        #[test]
        fn missing_user_bin_dirs_are_skipped() {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(prepend_user_bin_dirs("/usr/bin", dir.path()), "/usr/bin");
        }

        #[test]
        fn existing_entries_are_not_duplicated() {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("bin")).unwrap();
            let path = format!("/usr/bin:{}/bin", dir.path().display());
            assert_eq!(prepend_user_bin_dirs(&path, dir.path()), path);
        }

        #[tokio::test]
        async fn non_login_shell_skips_probe() {
            let dir = tempfile::tempdir().unwrap();
            let env = probing(dir.path(), Duration::from_secs(5));
            let u = user(dir.path(), "/usr/sbin/nologin");
            assert_eq!(env.path_for(&u).await, "/defs/bin");
        }

        #[tokio::test]
        async fn fallback_path_is_used_without_login_defs() {
            let dir = tempfile::tempdir().unwrap();
            let env =
                JobEnv::with_settings(None, false, dir.path().join("none"), Duration::from_secs(5));
            let u = user(dir.path(), "/usr/sbin/nologin");
            assert_eq!(env.path_for(&u).await, FALLBACK_PATH);
        }

        #[tokio::test]
        async fn probe_runs_login_shell_directly() {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            fs::create_dir(&home).unwrap();
            fs::create_dir(home.join("bin")).unwrap();
            let log = dir.path().join("log");
            fs::create_dir(&log).unwrap();
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "echo run >> {l}/runs\nprintf '%s\\n' \"$@\" > {l}/args\npwd > {l}/cwd\n\
                     /usr/bin/env | /usr/bin/grep -v '^_=\\|^PWD=\\|^OLDPWD=' | /usr/bin/sort > {l}/env\n\
                     echo banner\nprintf '\\n__QJOB_PATH__=/probe/bin\\n'",
                    l = log.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(5));
            let u = user(&home, shell.to_str().unwrap());

            let first = env.path_for(&u).await;
            assert_eq!(first, format!("{}/bin:/probe/bin", home.display()));

            let args = fs::read_to_string(log.join("args")).unwrap();
            let args: Vec<&str> = args.lines().collect();
            assert_eq!(&args[..2], ["-l", "-c"]);
            assert!(
                args[2].starts_with("printf '\\n__QJOB_PATH__=%s\\n'"),
                "{args:?}"
            );
            assert_eq!(args.len(), 3);

            assert_eq!(
                fs::read_to_string(log.join("cwd")).unwrap().trim(),
                home.to_str().unwrap()
            );
            let seen = fs::read_to_string(log.join("env")).unwrap();
            let expected = format!(
                "HOME={h}\nLOGNAME=alice\nPATH=/defs/bin\nSHELL={s}\nTERM=dumb\nUSER=alice\n",
                h = home.display(),
                s = shell.display()
            );
            assert_eq!(seen, expected);

            assert_eq!(env.path_for(&u).await, first);
            assert_eq!(
                fs::read_to_string(log.join("runs"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }

        #[tokio::test]
        async fn probe_uses_the_last_marker_line() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "fakesh",
                "printf '__QJOB_PATH__=/first\\n__QJOB_PATH__=/last\\ntrailer\\n'",
            );
            let env = probing(dir.path(), Duration::from_secs(5));
            assert_eq!(
                env.path_for(&user(dir.path(), shell.to_str().unwrap()))
                    .await,
                "/last"
            );
        }

        #[tokio::test]
        async fn failed_probes_fall_back_and_are_cached_briefly() {
            let dir = tempfile::tempdir().unwrap();
            let runs = dir.path().join("runs");
            let cases = [
                "printf '__QJOB_PATH__=\\n'",
                "echo no marker",
                "printf '__QJOB_PATH__=/x\\n'; exit 3",
            ];
            for (i, body) in cases.iter().enumerate() {
                let shell = write_script(
                    dir.path(),
                    &format!("sh{i}"),
                    &format!("echo r >> {}\n{body}", runs.display()),
                );
                let env = probing(dir.path(), Duration::from_secs(5));
                let u = user(dir.path(), shell.to_str().unwrap());
                assert_eq!(env.path_for(&u).await, "/defs/bin", "case {i}");
                assert_eq!(env.path_for(&u).await, "/defs/bin", "case {i}");
                assert_eq!(
                    fs::read_to_string(&runs).unwrap().lines().count(),
                    1,
                    "case {i}"
                );
                fs::remove_file(&runs).unwrap();
            }
        }

        #[tokio::test]
        async fn missing_shell_falls_back() {
            let dir = tempfile::tempdir().unwrap();
            let env = probing(dir.path(), Duration::from_secs(5));
            assert_eq!(
                env.path_for(&user(dir.path(), "/nonexistent/shell")).await,
                "/defs/bin"
            );
        }

        #[tokio::test]
        async fn probe_timeout_kills_the_shell() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!("echo $$ > {}\n/usr/bin/sleep 60", pidfile.display()),
            );
            let env = probing(dir.path(), Duration::from_secs(1));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/defs/bin");
            assert!(started.elapsed() < Duration::from_secs(4));
            assert!(!pid_exists(pid_in(&pidfile)));
        }

        #[tokio::test]
        async fn probe_output_is_bounded() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "echo $$ > {}\n/usr/bin/yes\nprintf '__QJOB_PATH__=/late\\n'",
                    pidfile.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(5));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/defs/bin");
            assert!(started.elapsed() < Duration::from_secs(3));
            assert!(!pid_exists(pid_in(&pidfile)));
        }
    }

    mod log_paths {
        use super::*;

        #[test]
        fn logs_are_next_to_the_script() {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().canonicalize().unwrap();
            let (out, err) = log_paths(&dir.path().join("job.sh"), "abc123");
            assert_eq!(out, real.join("job.sh.abc123.stdout.log"));
            assert_eq!(err, real.join("job.sh.abc123.stderr.log"));
        }
    }

    /// Runs a future to completion on a throwaway runtime, for the tests that are not async.
    fn tokio_test<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }
}
