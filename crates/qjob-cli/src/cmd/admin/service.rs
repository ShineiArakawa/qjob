//! `qjob admin install`, `uninstall`, `up` and `down`: the systemd side of qjob.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use qjob_supervisor::cgroup::{Hierarchy, SYS_FS_CGROUP, find_v2};

use super::super::{Failure, Outcome, println_styled};
use crate::cli::InstallArgs;
use crate::style;
use crate::units::{
    DAEMON_UNIT, JOBS_UNIT, LEGACY_UNITS, LOGIND_CONFIG, LOGIND_DROPIN, daemon_unit, job_cgroup,
    jobs_unit,
};

/// What the commands need from the host; the real one runs `systemctl`.
pub trait System {
    /// Runs `systemctl <args>`; `true` when it succeeded.
    ///
    /// # Errors
    ///
    /// When `systemctl` cannot be started.
    fn systemctl(&mut self, args: &[&str]) -> io::Result<bool>;
    /// Whether the process runs as root.
    fn is_root(&self) -> bool;
    /// The host's cgroup v2 hierarchy, in which systemd keeps its units; `None` without one.
    fn cgroup_v2(&self) -> Option<Hierarchy>;
}

/// The real host.
#[derive(Debug)]
pub struct SystemctlHost;

impl System for SystemctlHost {
    fn systemctl(&mut self, args: &[&str]) -> io::Result<bool> {
        Ok(Command::new("systemctl").args(args).status()?.success())
    }

    fn is_root(&self) -> bool {
        nix::unistd::geteuid().is_root()
    }

    fn cgroup_v2(&self) -> Option<Hierarchy> {
        find_v2(Path::new(SYS_FS_CGROUP))
    }
}

/// Where the files go.
#[derive(Clone, Debug)]
pub struct Dirs {
    /// Directory of the unit files.
    pub units: PathBuf,
    /// Directory of the logind drop-ins.
    pub logind: PathBuf,
}

impl Default for Dirs {
    fn default() -> Self {
        Self {
            units: "/etc/systemd/system".into(),
            logind: "/etc/systemd/logind.conf.d".into(),
        }
    }
}

/// What `install` is given: the command-line options and the qjob executable.
#[derive(Debug)]
pub struct InstallOpts {
    /// Options of the command.
    pub args: InstallArgs,
    /// Absolute path of the qjob executable.
    pub exe: PathBuf,
    /// The `--env-file` the daemon is started with, if one was given.
    pub env_file: Option<PathBuf>,
}

/// The units this version owns, then those of the Python version.
fn all_units() -> impl Iterator<Item = &'static str> {
    [DAEMON_UNIT, JOBS_UNIT].into_iter().chain(LEGACY_UNITS)
}

/// Prints a line of progress; a closed stdout is no reason to fail.
fn say(line: impl std::fmt::Display) -> Result<()> {
    println_styled(line).map_err(|_| anyhow::anyhow!("cannot write to stdout"))
}

fn require_root(sys: &dyn System, command: &str) -> Result<()> {
    if !sys.is_root() {
        bail!("'qjob admin {command}' must be run as root.");
    }
    Ok(())
}

/// Runs `systemctl`; a failure is an error.
fn must(sys: &mut dyn System, args: &[&str]) -> Result<()> {
    let ok = sys
        .systemctl(args)
        .with_context(|| format!("cannot run systemctl {}", args.join(" ")))?;
    if !ok {
        bail!("`systemctl {}` failed.", args.join(" "));
    }
    Ok(())
}

/// UTF-8 text of `path`, as the unit file needs it.
fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not valid UTF-8.", path.display()))
}

/// Writes `content` as mode 0644 to `path`, through a temporary file and a rename.
fn write_atomically(path: &Path, content: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "no file name"))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(temp_name);
    let result = (|| {
        let mut file: File = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&temp)?;
        // The umask may have removed bits.
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// The options of `admin daemon` that the unit pins.
fn daemon_args(args: &InstallArgs) -> Result<Vec<String>> {
    let mut out: Vec<String> = [
        ("--host", args.host.clone()),
        ("--port", args.port.to_string()),
        ("--log-level", args.log_level.clone()),
        ("--poll-interval", args.poll_interval.to_string()),
        ("--max-workers", args.max_workers.to_string()),
    ]
    .into_iter()
    .flat_map(|(option, value)| [option.to_owned(), value])
    .collect();
    for (option, file) in [("--tls-cert", &args.tls_cert), ("--tls-key", &args.tls_key)] {
        if let Some(file) = file {
            out.extend([option.to_owned(), utf8(&absolute(file)?)?.to_owned()]);
        }
    }
    Ok(out)
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))
}

/// What jobs go without on a host whose cgroup v2 hierarchy lacks controllers; `None` when it
/// has those that qjob uses.
fn missing_controllers(v2: &Hierarchy) -> Option<String> {
    let mount = v2.mount.display();
    let without = match (v2.controllers.memory, v2.controllers.cpuset) {
        (true, true) => return None,
        (false, true) => "the memory controller: jobs run without memory limits",
        (true, false) => {
            "the cpuset controller: jobs are pinned to their CPUs by CPU affinity only"
        }
        (false, false) => {
            "the memory and cpuset controllers: jobs run without memory limits and are pinned \
             to their CPUs by CPU affinity only"
        }
    };
    Some(format!(
        "the cgroup v2 hierarchy at {mount} does not offer {without}. qjob does not use cgroup \
         v1, which holds them on this host (see \"Hosts with cgroup v1\" in \
         docs/installation.md)."
    ))
}

/// Makes systemd-logind read its configuration again; `false` when it could not be told to.
///
/// Its unit can be reloaded from systemd 253 on. An older systemd-logind reads its
/// configuration again on SIGHUP all the same, which is what a reload sends.
fn reload_logind(sys: &mut dyn System) -> bool {
    sys.systemctl(&["reload", "systemd-logind"]).ok() == Some(true)
        || sys
            .systemctl(&["kill", "--kill-who=main", "--signal=HUP", "systemd-logind"])
            .ok()
            == Some(true)
}

/// Installs the units and enables the daemon.
///
/// The daemon is given the cgroup of the jobs unit in the host's cgroup v2 hierarchy, wherever
/// that is mounted; controllers that the hierarchy lacks are named in a warning.
///
/// # Errors
///
/// When not root, when units of the Python version exist, when the host has no cgroup v2
/// hierarchy, or when a file or `systemctl` step fails. The first three leave nothing behind.
pub fn install(sys: &mut dyn System, dirs: &Dirs, opts: &InstallOpts) -> Result<()> {
    require_root(sys, "install")?;
    for legacy in LEGACY_UNITS {
        if dirs.units.join(legacy).exists() {
            bail!(
                "The unit {legacy} of the Python version of qjob is installed. \
                 Run `qjob admin uninstall` first."
            );
        }
    }
    let Some(v2) = sys.cgroup_v2() else {
        bail!(
            "This host has no cgroup v2 hierarchy at {SYS_FS_CGROUP} or \
             {SYS_FS_CGROUP}/unified. qjob runs its jobs in one."
        );
    };
    let job_cgroup = job_cgroup(&v2.mount);
    let args = &opts.args;
    let exe = utf8(&opts.exe)?;
    let env_file = opts.env_file.as_deref().map(absolute).transpose()?;
    if let Some(env_file) = &env_file {
        utf8(env_file)?;
    }
    let daemon_args = daemon_args(args)?;

    fs::create_dir_all(&dirs.units)
        .with_context(|| format!("cannot create {}", dirs.units.display()))?;
    let units = [
        (JOBS_UNIT, jobs_unit(Path::new(exe))),
        (
            DAEMON_UNIT,
            daemon_unit(
                Path::new(exe),
                env_file.as_deref(),
                &job_cgroup,
                &daemon_args,
            ),
        ),
    ];
    for (name, content) in units {
        let path = dirs.units.join(name);
        write_atomically(&path, &content)
            .with_context(|| format!("cannot write {}", path.display()))?;
        say(format_args!(
            "{} {}",
            style::success("Written"),
            path.display()
        ))?;
    }
    let logind = !args.no_logind_config;
    if logind {
        fs::create_dir_all(&dirs.logind)
            .with_context(|| format!("cannot create {}", dirs.logind.display()))?;
        let path = dirs.logind.join(LOGIND_DROPIN);
        write_atomically(&path, LOGIND_CONFIG)
            .with_context(|| format!("cannot write {}", path.display()))?;
        say(format_args!(
            "{} {}",
            style::success("Written"),
            path.display()
        ))?;
    }

    must(sys, &["daemon-reload"])?;
    say(format_args!(
        "{} systemd daemon.",
        style::success("Reloaded")
    ))?;
    if logind {
        if reload_logind(sys) {
            say(format_args!(
                "{} the logind configuration (RemoveIPC=no) so that logging out does \
                 not remove the files of jobs; systemd-logind was reloaded.",
                style::success("Changed")
            ))?;
        } else {
            style::warning(
                "the logind configuration was written, but systemd-logind could not be \
                 told to read it (`systemctl reload systemd-logind`, or SIGHUP before \
                 systemd 253); it takes effect when systemd-logind next starts.",
            );
        }
    }
    if let Some(missing) = missing_controllers(&v2) {
        style::warning(missing);
    }
    must(sys, &["enable", DAEMON_UNIT])?;
    say(format_args!(
        "Service {} (will start on boot).",
        style::success("enabled")
    ))?;
    say("Run `qjob admin up` to start qjob now.")?;
    Ok(())
}

/// Stops and removes all units, old and new, and the logind drop-in.
///
/// Asks first when the jobs unit or `qjob-scheduler.service` is active, unless `assume_yes`.
///
/// # Errors
///
/// When not root, when the answer is no, or when a file cannot be removed.
pub fn uninstall(sys: &mut dyn System, dirs: &Dirs, assume_yes: bool) -> Result<()> {
    uninstall_with(sys, dirs, assume_yes, &mut ask_on_stdin)
}

fn ask_on_stdin(running: &[&str]) -> io::Result<bool> {
    let mut out = io::stdout().lock();
    write!(
        out,
        "Active: {}. Stopping them terminates every running job. Continue? [y/N] ",
        running.join(" and ")
    )?;
    out.flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// [`uninstall`] with the question as a parameter.
fn uninstall_with(
    sys: &mut dyn System,
    dirs: &Dirs,
    assume_yes: bool,
    ask: &mut dyn FnMut(&[&str]) -> io::Result<bool>,
) -> Result<()> {
    require_root(sys, "uninstall")?;
    // The jobs of the Python scheduler live in its own unit, so it counts too.
    let mut running = Vec::new();
    for unit in [JOBS_UNIT, LEGACY_UNITS[1]] {
        if sys.systemctl(&["is-active", "--quiet", unit]).ok() == Some(true) {
            running.push(unit);
        }
    }
    if !running.is_empty() && !assume_yes && !ask(&running).context("cannot read the answer")? {
        bail!("Aborted. Nothing was changed.");
    }
    for unit in all_units() {
        // Not installed or not running is fine.
        let _ = sys.systemctl(&["disable", "--now", unit]);
    }
    let files = all_units()
        .map(|unit| (dirs.units.join(unit), false))
        .chain([(dirs.logind.join(LOGIND_DROPIN), true)]);
    let mut logind_removed = false;
    for (path, is_logind) in files {
        match fs::remove_file(&path) {
            Ok(()) => {
                logind_removed |= is_logind;
                say(format_args!(
                    "{} {}",
                    style::success("Removed"),
                    path.display()
                ))?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                say(format_args!("Not found, skipping: {}", path.display()))?;
            }
            Err(e) => return Err(e).with_context(|| format!("cannot remove {}", path.display())),
        }
    }
    must(sys, &["daemon-reload"])?;
    if logind_removed {
        reload_logind(sys);
    }
    say(format_args!("Services {}.", style::success("uninstalled")))?;
    Ok(())
}

/// Starts the daemon (and, through its dependency, the jobs unit).
///
/// # Errors
///
/// When not root or `systemctl` fails.
pub fn up(sys: &mut dyn System) -> Result<()> {
    require_root(sys, "up")?;
    if !sys
        .systemctl(&["start", DAEMON_UNIT])
        .context("cannot run systemctl")?
    {
        bail!("`systemctl start {DAEMON_UNIT}` failed. Has `qjob admin install` been run?");
    }
    say(format_args!("qjob {}.", style::success("started")))?;
    Ok(())
}

/// Stops the daemon; with `kill_jobs` also the jobs unit, which ends every running job.
///
/// # Errors
///
/// When not root or `systemctl` fails.
pub fn down(sys: &mut dyn System, kill_jobs: bool) -> Result<()> {
    require_root(sys, "down")?;
    must(sys, &["stop", DAEMON_UNIT])?;
    if kill_jobs {
        must(sys, &["stop", JOBS_UNIT])?;
        say(format_args!(
            "qjob {}; all running jobs were terminated.",
            style::success("stopped")
        ))?;
    } else {
        say(format_args!(
            "qjob {}; running jobs continue. Use `qjob admin down --kill-jobs` to \
             terminate them.",
            style::success("stopped")
        ))?;
    }
    Ok(())
}

fn outcome(result: Result<()>) -> Outcome {
    result.map_err(|e| Failure::msg(format!("{e:#}")))
}

/// `admin install` on the real host and directories.
pub fn install_command(args: InstallArgs, env_file: Option<&Path>) -> Outcome {
    outcome(
        std::env::current_exe()
            .and_then(fs::canonicalize)
            .context("cannot find the qjob executable")
            .and_then(|exe| {
                install(
                    &mut SystemctlHost,
                    &Dirs::default(),
                    &InstallOpts {
                        args,
                        exe,
                        env_file: env_file.map(Path::to_path_buf),
                    },
                )
            }),
    )
}

/// `admin uninstall` on the real host and directories.
pub fn uninstall_command(yes: bool) -> Outcome {
    outcome(uninstall(&mut SystemctlHost, &Dirs::default(), yes))
}

/// `admin up` on the real host.
pub fn up_command() -> Outcome {
    outcome(up(&mut SystemctlHost))
}

/// `admin down` on the real host.
pub fn down_command(kill_jobs: bool) -> Outcome {
    outcome(down(&mut SystemctlHost, kill_jobs))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use qjob_supervisor::cgroup::Controllers;

    use super::*;
    use crate::units::LOGIND_CONFIG;

    const RELOAD: &str = "reload systemd-logind";
    const HUP: &str = "kill --kill-who=main --signal=HUP systemd-logind";

    /// Records the calls and answers as told; never runs anything.
    struct Fake {
        root: bool,
        active: BTreeSet<&'static str>,
        failing: BTreeSet<&'static str>,
        calls: Vec<String>,
        cgroup: Option<Hierarchy>,
    }

    impl Fake {
        /// Root on a host with only cgroup v2.
        fn root() -> Self {
            Self {
                root: true,
                active: BTreeSet::new(),
                failing: BTreeSet::new(),
                calls: Vec::new(),
                cgroup: Some(hierarchy("/sys/fs/cgroup", true, true)),
            }
        }
    }

    fn hierarchy(mount: &str, cpuset: bool, memory: bool) -> Hierarchy {
        Hierarchy {
            mount: mount.into(),
            controllers: Controllers { cpuset, memory },
        }
    }

    impl System for Fake {
        fn systemctl(&mut self, args: &[&str]) -> io::Result<bool> {
            let call = args.join(" ");
            self.calls.push(call.clone());
            if let ["is-active", "--quiet", unit] = args {
                return Ok(self.active.contains(unit));
            }
            Ok(!self.failing.contains(call.as_str()))
        }

        fn is_root(&self) -> bool {
            self.root
        }

        fn cgroup_v2(&self) -> Option<Hierarchy> {
            self.cgroup.clone()
        }
    }

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            units: root.join("system"),
            logind: root.join("logind.conf.d"),
        }
    }

    fn opts(no_logind: bool) -> InstallOpts {
        use clap::Parser;
        let mut words = vec!["qjob", "admin", "install"];
        if no_logind {
            words.push("--no-logind-config");
        }
        let cli = crate::cli::Cli::parse_from(words);
        let crate::cli::Command::Admin(crate::cli::AdminCommand::Install(args)) = cli.command
        else {
            unreachable!()
        };
        InstallOpts {
            args,
            exe: "/usr/local/bin/qjob".into(),
            env_file: None,
        }
    }

    fn tree(root: &Path) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                out.push(path.clone());
                if path.is_dir() {
                    walk(&path, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out
    }

    #[test]
    fn install_writes_the_files_and_calls_systemctl_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        install(&mut sys, &dirs, &opts(false)).unwrap();
        assert_eq!(
            sys.calls,
            [
                "daemon-reload",
                "reload systemd-logind",
                "enable qjob.service"
            ]
        );
        let daemon = fs::read_to_string(dirs.units.join(DAEMON_UNIT)).unwrap();
        assert!(daemon.contains(
            "ExecStart=/usr/local/bin/qjob admin daemon --job-cgroup \
             /sys/fs/cgroup/system.slice/qjob-jobs.service --host 127.0.0.1 --port 8000 \
             --log-level info --poll-interval 30 --max-workers 64\n"
        ));
        let jobs = fs::read_to_string(dirs.units.join(JOBS_UNIT)).unwrap();
        assert!(jobs.contains("ExecStart=/usr/local/bin/qjob internal hold\n"));
        assert_eq!(
            fs::read_to_string(dirs.logind.join(LOGIND_DROPIN)).unwrap(),
            LOGIND_CONFIG
        );
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(dirs.units.join(DAEMON_UNIT))
                .unwrap()
                .permissions(),
        );
        assert_eq!(mode & 0o777, 0o644);
        // Nothing but the three files: no temporary file is left.
        assert_eq!(tree(tmp.path()).len(), 3 + 2);
    }

    #[test]
    fn install_replaces_existing_units() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        fs::create_dir_all(&dirs.units).unwrap();
        fs::write(dirs.units.join(DAEMON_UNIT), "old").unwrap();
        install(&mut Fake::root(), &dirs, &opts(true)).unwrap();
        let daemon = fs::read_to_string(dirs.units.join(DAEMON_UNIT)).unwrap();
        assert!(daemon.starts_with("[Unit]"));
    }

    #[test]
    fn install_without_logind_config_leaves_logind_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        install(&mut sys, &dirs, &opts(true)).unwrap();
        assert_eq!(sys.calls, ["daemon-reload", "enable qjob.service"]);
        assert!(!dirs.logind.exists());
    }

    #[test]
    fn install_refuses_while_python_units_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        fs::create_dir_all(&dirs.units).unwrap();
        fs::write(dirs.units.join("qjob-server.service"), "old").unwrap();
        let mut sys = Fake::root();
        let error = install(&mut sys, &dirs, &opts(false)).unwrap_err();
        assert!(
            error.to_string().contains("qjob admin uninstall"),
            "{error}"
        );
        assert_eq!(sys.calls, Vec::<String>::new());
        assert_eq!(fs::read_dir(&dirs.units).unwrap().count(), 1);
        assert!(!dirs.logind.exists());
    }

    #[test]
    fn install_needs_root_and_writes_nothing_without_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        sys.root = false;
        let error = install(&mut sys, &dirs, &opts(false)).unwrap_err();
        assert!(error.to_string().contains("must be run as root"), "{error}");
        assert_eq!(sys.calls, Vec::<String>::new());
        assert_eq!(tree(tmp.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn install_points_the_daemon_at_the_hybrid_cgroup_v2_mount() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        sys.cgroup = Some(hierarchy("/sys/fs/cgroup/unified", false, false));
        install(&mut sys, &dirs, &opts(true)).unwrap();
        let daemon = fs::read_to_string(dirs.units.join(DAEMON_UNIT)).unwrap();
        assert!(
            daemon.contains(
                "admin daemon --job-cgroup \
                 /sys/fs/cgroup/unified/system.slice/qjob-jobs.service --host 127.0.0.1 "
            ),
            "{daemon}"
        );
        assert_eq!(sys.calls, ["daemon-reload", "enable qjob.service"]);
    }

    #[test]
    fn install_refuses_a_host_without_cgroup_v2_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sys = Fake::root();
        sys.cgroup = None;
        let error = install(&mut sys, &dirs(tmp.path()), &opts(false)).unwrap_err();
        assert!(
            error.to_string().contains("no cgroup v2 hierarchy"),
            "{error}"
        );
        assert_eq!(sys.calls, Vec::<String>::new());
        assert_eq!(tree(tmp.path()), Vec::<PathBuf>::new());
    }

    #[test]
    fn missing_controllers_are_named_with_what_jobs_go_without() {
        let notice =
            |cpuset, memory| missing_controllers(&hierarchy("/cg/unified", cpuset, memory));
        assert_eq!(notice(true, true), None);
        let both = notice(false, false).unwrap();
        assert!(both.starts_with("the cgroup v2 hierarchy at /cg/unified does not offer the memory and cpuset controllers: "), "{both}");
        assert!(
            both.contains("without memory limits and are pinned"),
            "{both}"
        );
        let memory = notice(true, false).unwrap();
        assert!(
            memory.contains("the memory controller: jobs run without memory limits. "),
            "{memory}"
        );
        let cpuset = notice(false, true).unwrap();
        assert!(
            cpuset.contains("the cpuset controller: jobs are pinned"),
            "{cpuset}"
        );
        assert!(!cpuset.contains("memory"), "{cpuset}");
    }

    #[test]
    fn logind_gets_sighup_where_its_unit_cannot_be_reloaded() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        sys.failing.insert(RELOAD);
        install(&mut sys, &dirs, &opts(false)).unwrap();
        assert_eq!(
            sys.calls,
            ["daemon-reload", RELOAD, HUP, "enable qjob.service"]
        );

        // Neither works: the install goes on.
        let mut sys = Fake::root();
        sys.failing.extend([RELOAD, HUP]);
        install(&mut sys, &dirs, &opts(false)).unwrap();
        assert_eq!(sys.calls.last().unwrap(), "enable qjob.service");

        let mut sys = Fake::root();
        sys.failing.insert(RELOAD);
        uninstall_with(&mut sys, &dirs, true, &mut |_| panic!()).unwrap();
        assert_eq!(sys.calls[sys.calls.len() - 2..], [RELOAD, HUP]);
    }

    #[test]
    fn install_reports_a_failing_systemctl() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sys = Fake::root();
        sys.failing.insert("enable qjob.service");
        let error = install(&mut sys, &dirs(tmp.path()), &opts(false)).unwrap_err();
        assert!(error.to_string().contains("enable qjob.service"), "{error}");
    }

    #[test]
    fn install_pins_the_given_options() {
        use clap::Parser;
        let cli = crate::cli::Cli::parse_from([
            "qjob",
            "admin",
            "install",
            "--env-file",
            "/etc/my q.env",
            "--host",
            "0.0.0.0",
            "-p",
            "9000",
            "--poll-interval",
            "2.5",
            "--tls-cert",
            "/c.pem",
            "--tls-key",
            "/k.pem",
        ]);
        let crate::cli::Command::Admin(crate::cli::AdminCommand::Install(args)) = cli.command
        else {
            unreachable!()
        };
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let opts = InstallOpts {
            args,
            exe: "/usr/local/bin/qjob".into(),
            env_file: Some("/etc/my q.env".into()),
        };
        install(&mut Fake::root(), &dirs, &opts).unwrap();
        let daemon = fs::read_to_string(dirs.units.join(DAEMON_UNIT)).unwrap();
        assert!(daemon.contains(
            "ExecStart=/usr/local/bin/qjob --env-file \"/etc/my q.env\" admin daemon \
             --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service --host 0.0.0.0 \
             --port 9000 --log-level info --poll-interval 2.5 --max-workers 64 \
             --tls-cert /c.pem --tls-key /k.pem\n"
        ));
    }

    fn installed(tmp: &Path) -> Dirs {
        let dirs = dirs(tmp);
        fs::create_dir_all(&dirs.units).unwrap();
        fs::create_dir_all(&dirs.logind).unwrap();
        for unit in all_units() {
            fs::write(dirs.units.join(unit), "x").unwrap();
        }
        fs::write(dirs.logind.join(LOGIND_DROPIN), "x").unwrap();
        dirs
    }

    #[test]
    fn uninstall_removes_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = installed(tmp.path());
        let mut sys = Fake::root();
        uninstall_with(&mut sys, &dirs, false, &mut |_| {
            panic!("no question expected")
        })
        .unwrap();
        assert_eq!(
            sys.calls,
            [
                "is-active --quiet qjob-jobs.service",
                "is-active --quiet qjob-scheduler.service",
                "disable --now qjob.service",
                "disable --now qjob-jobs.service",
                "disable --now qjob-server.service",
                "disable --now qjob-scheduler.service",
                "daemon-reload",
                "reload systemd-logind",
            ]
        );
        assert!(tree(tmp.path()).iter().all(|p| p.is_dir()));
    }

    #[test]
    fn uninstall_ignores_what_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let mut sys = Fake::root();
        sys.failing.insert("disable --now qjob.service");
        uninstall_with(&mut sys, &dirs, true, &mut |_| panic!()).unwrap();
        assert_eq!(sys.calls.last().unwrap(), "daemon-reload");
    }

    #[test]
    fn uninstall_asks_when_jobs_are_running() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = installed(tmp.path());
        let mut sys = Fake::root();
        sys.active.insert(JOBS_UNIT);
        let mut asked = 0;
        let error = uninstall_with(&mut sys, &dirs, false, &mut |units| {
            asked += 1;
            assert_eq!(units, [JOBS_UNIT]);
            Ok(false)
        })
        .unwrap_err();
        assert!(error.to_string().contains("Nothing was changed"), "{error}");
        assert_eq!(asked, 1);
        assert_eq!(
            sys.calls,
            [
                "is-active --quiet qjob-jobs.service",
                "is-active --quiet qjob-scheduler.service"
            ]
        );
        assert!(dirs.units.join(DAEMON_UNIT).exists());

        let mut sys = Fake::root();
        sys.active.insert(JOBS_UNIT);
        uninstall_with(&mut sys, &dirs, false, &mut |_| Ok(true)).unwrap();
        assert!(!dirs.units.join(DAEMON_UNIT).exists());
    }

    #[test]
    fn uninstall_asks_when_only_the_python_scheduler_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = installed(tmp.path());
        let mut sys = Fake::root();
        sys.active.insert("qjob-scheduler.service");
        let mut named = Vec::new();
        let error = uninstall_with(&mut sys, &dirs, false, &mut |units| {
            named = units.iter().map(|u| (*u).to_owned()).collect();
            Ok(false)
        })
        .unwrap_err();
        assert!(error.to_string().contains("Nothing was changed"), "{error}");
        assert_eq!(named, ["qjob-scheduler.service"]);
        assert!(sys.calls.iter().all(|c| c.starts_with("is-active")));
        assert!(dirs.units.join("qjob-scheduler.service").exists());

        let mut sys = Fake::root();
        sys.active.insert("qjob-scheduler.service");
        uninstall_with(&mut sys, &dirs, false, &mut |_| Ok(true)).unwrap();
        assert!(!dirs.units.join("qjob-scheduler.service").exists());
    }

    #[test]
    fn uninstall_yes_skips_the_question() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = installed(tmp.path());
        let mut sys = Fake::root();
        sys.active.insert(JOBS_UNIT);
        uninstall_with(&mut sys, &dirs, true, &mut |_| panic!()).unwrap();
        assert!(!dirs.units.join(DAEMON_UNIT).exists());
    }

    #[test]
    fn uninstall_needs_root_first() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = installed(tmp.path());
        let mut sys = Fake::root();
        sys.root = false;
        assert!(uninstall(&mut sys, &dirs, true).is_err());
        assert_eq!(sys.calls, Vec::<String>::new());
        assert!(dirs.units.join(DAEMON_UNIT).exists());
    }

    #[test]
    fn down_stops_the_daemon_and_by_request_the_jobs() {
        let mut sys = Fake::root();
        down(&mut sys, false).unwrap();
        assert_eq!(sys.calls, ["stop qjob.service"]);
        let mut sys = Fake::root();
        down(&mut sys, true).unwrap();
        assert_eq!(sys.calls, ["stop qjob.service", "stop qjob-jobs.service"]);
    }

    #[test]
    fn up_starts_the_daemon() {
        let mut sys = Fake::root();
        up(&mut sys).unwrap();
        assert_eq!(sys.calls, ["start qjob.service"]);
        let mut sys = Fake::root();
        sys.failing.insert("start qjob.service");
        assert!(up(&mut sys).unwrap_err().to_string().contains("install"));
    }

    #[test]
    fn up_and_down_need_root() {
        let mut sys = Fake::root();
        sys.root = false;
        assert!(up(&mut sys).is_err());
        assert!(down(&mut sys, true).is_err());
        assert_eq!(sys.calls, Vec::<String>::new());
    }
}
