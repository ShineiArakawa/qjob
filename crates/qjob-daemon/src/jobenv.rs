//! The job's identity, `PATH`, environment variables and log file names.
//!
//! The daemon runs as root, so this module decides what a job may see of it: the environment
//! is rebuilt from scratch, and the `PATH` probe starts the user's login shell directly instead
//! of going through PAM, which would open (and later close) a logind session.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CString, OsString};
use std::io::{ErrorKind, Read};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Gid, Pid, User, getgrouplist};
use qjob_spawn::{Credentials, Output, SpawnSpec, pidfd_open, spawn};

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

/// Looks `name` up in the password database; `None` when there is no such account.
///
/// A name that is empty or contains `/` or NUL names no account; NSS is not asked. Blocking.
///
/// # Errors
///
/// Fails when the lookup itself fails.
pub fn find_user(name: &str) -> nix::Result<Option<User>> {
    if name.is_empty() || name.contains(['/', '\0']) {
        return Ok(None);
    }
    match User::from_name(name) {
        // POSIX lets getpwnam_r report an absent user with these instead of a null result.
        Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM) => Ok(None),
        found => found,
    }
}

/// Looks `name` up in the password and group databases.
///
/// This is a blocking NSS call, so async callers wrap it in `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// Fails when the user does not exist (see [`find_user`]) or when the lookup itself fails.
pub fn lookup_user(name: &str) -> anyhow::Result<UserInfo> {
    let user = find_user(name)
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
    // database connection defaults of sqlx and libpq
    "DATABASE_URL",
    "PGHOST",
    "PGHOSTADDR",
    "PGPORT",
    "PGDATABASE",
    "PGUSER",
    "PGPASSWORD",
    "PGPASSFILE",
    "PGREQUIREAUTH",
    "PGCHANNELBINDING",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGOPTIONS",
    "PGAPPNAME",
    "PGSSLMODE",
    "PGREQUIRESSL",
    "PGSSLNEGOTIATION",
    "PGSSLCOMPRESSION",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGSSLCERTMODE",
    "PGSSLROOTCERT",
    "PGSSLCRL",
    "PGSSLCRLDIR",
    "PGSSLSNI",
    "PGREQUIREPEER",
    "PGSSLMINPROTOCOLVERSION",
    "PGSSLMAXPROTOCOLVERSION",
    "PGMINPROTOCOLVERSION",
    "PGMAXPROTOCOLVERSION",
    "PGGSSENCMODE",
    "PGKRBSRVNAME",
    "PGGSSLIB",
    "PGGSSDELEGATION",
    "PGCONNECT_TIMEOUT",
    "PGCLIENTENCODING",
    "PGTARGETSESSIONATTRS",
    "PGLOADBALANCEHOSTS",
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
    /// Entries of the daemon's env file; the daemon's environment wins over them.
    env_file: Vec<(String, String)>,
    drop_privileges: bool,
    login_defs: PathBuf,
    probe_timeout: Duration,
    cache: Mutex<HashMap<String, Cached>>,
    /// One lock per user, held across a probe so concurrent launches for a user probe once
    /// while other users are not held up.
    probing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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
            env_file: Vec::new(),
            drop_privileges,
            login_defs,
            probe_timeout,
            cache: Mutex::new(HashMap::new()),
            probing: Mutex::new(HashMap::new()),
        }
    }

    /// Adds the entries of the daemon's env file to what jobs inherit.
    #[must_use]
    pub fn with_env_file(mut self, entries: Vec<(String, String)>) -> Self {
        self.env_file = entries;
        self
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
        let lock = Arc::clone(
            self.probing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(user.name.clone())
                .or_default(),
        );
        let _guard = lock.lock().await;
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
    /// `base` is the daemon's environment; the env file's entries fill in the names it lacks.
    /// Daemon and session variables are dropped, then the user's identity, `path`, the GPU
    /// variables and the job's `QJOB_*` metadata are set.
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
        let mut env: BTreeMap<String, String> = base.collect();
        for (name, value) in &self.env_file {
            env.entry(name.clone()).or_insert_with(|| value.clone());
        }
        env.retain(|key, _| {
            !DAEMON_ONLY_ENV.contains(&key.as_str())
                && !DAEMON_ONLY_PREFIXES
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
        });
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
/// Blocking. The shell leads its own session, so after the probe ends, successfully or not, its
/// whole process group is killed and the shell is reaped. The kill comes first, while the shell
/// is still unreaped and its group ID cannot have been reused.
fn run_probe(spec: &SpawnSpec, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut child = spawn(spec).ok()?;
    let output = observe(&mut child, deadline, PROBE_OUTPUT_LIMIT);
    kill_group(&child);
    let status = child.wait().ok();
    let output = output?;
    if !status?.success() {
        return None;
    }
    parse_probe_output(&output)
}

/// Collects the child's output until the child exits, without reaping it.
///
/// Ends at the child's exit (then only what already sits in the pipe is read, so a background
/// process holding the pipe open does not matter), at `deadline`, or when the output passes
/// `limit` bytes; the last two return `None`.
pub(crate) fn observe(child: &mut Child, deadline: Instant, limit: usize) -> Option<Vec<u8>> {
    let mut stdout = child.stdout.take()?;
    let pidfd = pidfd_open(child.id()).ok()?;
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut pipe_open = true;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX);
        let mut fds = vec![PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
        if pipe_open {
            fds.push(PollFd::new(stdout.as_fd(), PollFlags::POLLIN));
        }
        match poll(&mut fds, timeout) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => return None,
        }
        let ready =
            |fd: Option<&PollFd>| fd.and_then(PollFd::revents).is_some_and(|r| !r.is_empty());
        if ready(fds.first()) {
            drain(&mut stdout, &mut data, limit)?;
            return Some(data);
        }
        if ready(fds.get(1)) {
            match stdout.read(&mut buffer) {
                Ok(0) => pipe_open = false,
                Ok(read) => data.extend_from_slice(&buffer[..read]),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
            if data.len() > limit {
                return None;
            }
        }
    }
}

/// Appends what is in the pipe right now to `data` without waiting for more.
fn drain(stdout: &mut ChildStdout, data: &mut Vec<u8>, limit: usize) -> Option<()> {
    let mut buffer = [0_u8; 4096];
    loop {
        let mut fds = [PollFd::new(stdout.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::ZERO) {
            Ok(0) => return Some(()),
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => return None,
        }
        match stdout.read(&mut buffer) {
            Ok(0) => return Some(()),
            Ok(read) => data.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
        if data.len() > limit {
            return None;
        }
    }
}

/// Sends SIGKILL to the process group led by the (unreaped) child.
pub(crate) fn kill_group(child: &Child) {
    if let Some(pid) = i32::try_from(child.id()).ok().filter(|pid| *pid > 1) {
        let _ = kill(Pid::from_raw(-pid), Signal::SIGKILL);
    }
}

/// Takes the value of the marker line, which must be the last non-empty line of the output.
///
/// The value is the rest of that line; an empty one, or one with a CR or NUL, is rejected.
fn parse_probe_output(output: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?;
    let line = text.split('\n').rfind(|line| !line.is_empty())?;
    let value = line.strip_prefix(PROBE_MARKER)?;
    (!value.is_empty() && !value.contains(['\r', '\0'])).then(|| value.to_owned())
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

/// Returns the stdout and stderr log paths, next to the script.
///
/// The path is used as it is: it was resolved as the job's user when the job was submitted,
/// and the daemon, which may be root, must not resolve links for a user.
#[must_use]
pub fn log_paths(script: &Path, job_id: &str) -> (PathBuf, PathBuf) {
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
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use nix::unistd::{User, getuid};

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
        let prelude = "[ -n \"$QJOB_TEST_WARM\" ] && exit 0";
        fs::write(&path, format!("#!/bin/sh\n{prelude}\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        warm_up(&path);
        path
    }

    /// Executes `path` once, retrying on `ETXTBSY`.
    ///
    /// A fork in another test thread can briefly hold a copy of the write descriptor of a
    /// script written just now, which makes its first exec fail. Once one exec succeeds the
    /// copies are gone.
    fn warm_up(path: &Path) {
        for _ in 0..200 {
            let result = std::process::Command::new(path)
                .env_clear()
                .env("QJOB_TEST_WARM", "1")
                .status();
            match result {
                Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => {
                    other.unwrap();
                    return;
                }
            }
        }
        panic!("{} stayed busy", path.display());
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

    /// Whether `pid` is a live process; a zombie that nobody reaped yet counts as gone.
    fn pid_exists(pid: i32) -> bool {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
    }

    /// Waits up to two seconds for `pid` to disappear.
    fn assert_gone(pid: i32) {
        for _ in 0..200 {
            if !pid_exists(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("process {pid} is still alive");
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
        fn env_file_entries_fill_in_behind_the_daemon_environment() {
            let file = [
                ("FROM_FILE", "file"),
                ("IN_BOTH", "file"),
                ("QJOB_FROM_FILE", "s3cret"),
                ("PGPASSWORD", "s3cret"),
                ("XDG_RUNTIME_DIR", "/run/user/0"),
            ];
            let jobs = JobEnv::new(None, false)
                .with_env_file(file.map(|(k, v)| (k.to_owned(), v.to_owned())).to_vec());
            let base = [("IN_BOTH", "process")];
            let u = user(Path::new("/h"), "/bin/sh");
            let env = jobs.build(pairs(&base), &u, "/p", "id", None, &[]);
            assert_eq!(env["FROM_FILE"], "file");
            assert_eq!(env["IN_BOTH"], "process");
            for name in ["QJOB_FROM_FILE", "PGPASSWORD", "XDG_RUNTIME_DIR"] {
                assert!(!env.contains_key(name), "{name} leaked");
            }
        }

        #[test]
        fn postgres_connection_defaults_are_dropped() {
            let dropped = [
                "DATABASE_URL",
                "PGHOST",
                "PGHOSTADDR",
                "PGPORT",
                "PGUSER",
                "PGPASSWORD",
                "PGPASSFILE",
                "PGDATABASE",
                "PGSERVICE",
                "PGSERVICEFILE",
                "PGOPTIONS",
                "PGSSLMODE",
                "PGSSLCERT",
                "PGSSLKEY",
                "PGSSLROOTCERT",
                "PGAPPNAME",
                "PGCHANNELBINDING",
                "PGREQUIREAUTH",
            ];
            let mut base: Vec<(&str, &str)> = dropped.iter().map(|k| (*k, "x")).collect();
            base.extend([("PGPLOT_DIR", "/opt/pgplot"), ("PGTZ", "UTC")]);
            let env = env_with(&user(Path::new("/h"), "/bin/sh"), &base, &[]);
            for name in dropped {
                assert!(!env.contains_key(name), "{name} leaked");
            }
            assert_eq!(env["PGPLOT_DIR"], "/opt/pgplot");
            assert_eq!(env["PGTZ"], "UTC");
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
                assert!(find_user(name).unwrap().is_none(), "{name:?}");
            }
            assert!(find_user("no-such-user-for-qjob-tests").unwrap().is_none());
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
                "printf '__QJOB_PATH__=/first\\n__QJOB_PATH__=/last\\n'",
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
            assert_gone(pid_in(&pidfile));
        }

        #[tokio::test]
        async fn probe_output_is_bounded() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "echo $$ > {}\n/usr/bin/head -c 200000 /dev/zero | /usr/bin/tr '\\0' x\n\
                     printf '\\n__QJOB_PATH__=/late\\n'\n/usr/bin/sleep 60",
                    pidfile.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(10));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/defs/bin");
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{:?}",
                started.elapsed()
            );
            assert_gone(pid_in(&pidfile));
        }

        #[tokio::test]
        async fn background_descendant_is_killed_after_success() {
            let dir = tempfile::tempdir().unwrap();
            let bg = dir.path().join("bg");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "/usr/bin/sleep 60 >/dev/null 2>&1 &\necho $! > {}\n\
                     printf '\\n__QJOB_PATH__=/probe/bin\\n'",
                    bg.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(5));
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/probe/bin");
            assert_gone(pid_in(&bg));
        }

        #[tokio::test]
        async fn background_child_holding_the_pipe_does_not_fail_the_probe() {
            let dir = tempfile::tempdir().unwrap();
            let bg = dir.path().join("bg");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "/usr/bin/sleep 60 &\necho $! > {}\nprintf '\\n__QJOB_PATH__=/probe/bin\\n'",
                    bg.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(10));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/probe/bin");
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{:?}",
                started.elapsed()
            );
            assert_gone(pid_in(&bg));
        }

        #[tokio::test]
        async fn shell_that_closes_stdout_and_keeps_running_hits_the_deadline() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "echo $$ > {}\nexec 1>&-\n/usr/bin/sleep 60",
                    pidfile.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(1));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/defs/bin");
            assert!(started.elapsed() < Duration::from_secs(4));
            assert_gone(pid_in(&pidfile));
        }

        #[tokio::test]
        async fn trickling_output_without_marker_hits_the_deadline() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let shell = write_script(
                dir.path(),
                "fakesh",
                &format!(
                    "echo $$ > {}\nwhile :; do printf x; /usr/bin/sleep 1; done",
                    pidfile.display()
                ),
            );
            let env = probing(dir.path(), Duration::from_secs(2));
            let started = Instant::now();
            let path = env
                .path_for(&user(dir.path(), shell.to_str().unwrap()))
                .await;
            assert_eq!(path, "/defs/bin");
            assert!(started.elapsed() < Duration::from_secs(5));
            assert_gone(pid_in(&pidfile));
        }

        #[tokio::test]
        async fn slow_probe_of_one_user_does_not_block_another() {
            let dir = tempfile::tempdir().unwrap();
            let slow = write_script(dir.path(), "slow", "/usr/bin/sleep 60");
            let fast = write_script(dir.path(), "fast", "printf '\\n__QJOB_PATH__=/fast\\n'");
            let env = std::sync::Arc::new(probing(dir.path(), Duration::from_secs(3)));
            let mut slow_user = user(dir.path(), slow.to_str().unwrap());
            slow_user.name = "slowpoke".into();
            let background = tokio::spawn({
                let env = std::sync::Arc::clone(&env);
                async move { env.path_for(&slow_user).await }
            });
            tokio::time::sleep(Duration::from_millis(200)).await;
            let started = Instant::now();
            assert_eq!(
                env.path_for(&user(dir.path(), fast.to_str().unwrap()))
                    .await,
                "/fast"
            );
            assert!(started.elapsed() < Duration::from_secs(2));
            assert_eq!(background.await.unwrap(), "/defs/bin");
        }

        #[test]
        fn marker_must_be_the_last_non_empty_line() {
            let parse = |text: &str| parse_probe_output(text.as_bytes());
            assert_eq!(
                parse("banner\n\n__QJOB_PATH__=/a:/b\n").as_deref(),
                Some("/a:/b")
            );
            assert_eq!(parse("__QJOB_PATH__=/a:/b\n\n\n").as_deref(), Some("/a:/b"));
            assert_eq!(parse("__QJOB_PATH__=/a\n/b\n"), None);
            assert_eq!(parse("__QJOB_PATH__=/a\r\n"), None);
            assert_eq!(parse("__QJOB_PATH__=/a\0b\n"), None);
            assert_eq!(parse("__QJOB_PATH__=\n"), None);
            assert_eq!(parse("__QJOB_PATH__= /a \n").as_deref(), Some(" /a "));
            assert_eq!(parse(""), None);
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

        /// The daemon is root: resolving a link would tell where it points, even in a
        /// directory the job's user may not enter.
        #[test]
        fn links_are_not_resolved() {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().canonicalize().unwrap();
            std::fs::create_dir(real.join("target")).unwrap();
            std::os::unix::fs::symlink(real.join("target"), real.join("link")).unwrap();
            fs::write(real.join("target/job.sh"), "").unwrap();
            let (out, err) = log_paths(&real.join("link/job.sh"), "abc123");
            assert_eq!(out, real.join("link/job.sh.abc123.stdout.log"));
            assert_eq!(err, real.join("link/job.sh.abc123.stderr.log"));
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
