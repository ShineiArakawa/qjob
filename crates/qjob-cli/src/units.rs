//! The systemd units and the logind drop-in that `qjob admin install` writes.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The daemon's unit.
pub const DAEMON_UNIT: &str = "qjob.service";
/// The unit whose cgroup holds the running jobs.
pub const JOBS_UNIT: &str = "qjob-jobs.service";
/// Units of the Python version; `install` refuses to run while they exist.
pub const LEGACY_UNITS: [&str; 2] = ["qjob-server.service", "qjob-scheduler.service"];
/// File name of the logind drop-in.
pub const LOGIND_DROPIN: &str = "50-qjob.conf";
/// Content of the logind drop-in.
pub const LOGIND_CONFIG: &str = "[Login]\nRemoveIPC=no\n";

/// The cgroup of [`JOBS_UNIT`], which the daemon runs jobs in, in the cgroup v2 hierarchy
/// mounted at `mount`.
#[must_use]
pub fn job_cgroup(mount: &Path) -> PathBuf {
    mount.join("system.slice").join(JOBS_UNIT)
}

/// Writes `word` so that systemd's command-line parser passes it on unchanged.
///
/// Words with anything beyond a small safe set are double-quoted; `%` and `$` are doubled
/// against specifiers and variable expansion (`systemd.service(5)`, "Command lines").
fn word(text: &str, dollar: bool) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(safe) {
        return text.to_owned();
    }
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' if dollar => out.push_str("$$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// An argument path; `$` is doubled.
fn path_word(path: &Path) -> String {
    word(&path.to_string_lossy(), true)
}

/// The executable: systemd takes it literally, so `$` stays single (`%` is still doubled).
fn exe_word(path: &Path) -> String {
    word(&path.to_string_lossy(), false)
}

/// The content of [`JOBS_UNIT`]: a process that only keeps the unit and its cgroup alive.
#[must_use]
pub fn jobs_unit(exe: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=qjob job container (cgroup for running jobs)\n\
         \n\
         [Service]\n\
         Type=notify\n\
         ExecStart={exe} internal hold\n\
         Delegate=yes\n\
         OOMPolicy=continue\n\
         OOMScoreAdjust=-1000\n\
         KillMode=control-group\n\
         TimeoutStopSec=30\n",
        exe = exe_word(exe)
    )
}

/// The content of [`DAEMON_UNIT`]; `daemon_args` follow `admin daemon --job-cgroup
/// <job_cgroup>`.
#[must_use]
pub fn daemon_unit(
    exe: &Path,
    env_file: Option<&Path>,
    job_cgroup: &Path,
    daemon_args: &[String],
) -> String {
    let mut exec = exe_word(exe);
    if let Some(env_file) = env_file {
        let _ = write!(exec, " --env-file {}", path_word(env_file));
    }
    let _ = write!(exec, " admin daemon --job-cgroup {}", path_word(job_cgroup));
    for arg in daemon_args {
        let _ = write!(exec, " {}", word(arg, true));
    }
    format!(
        "[Unit]\n\
         Description=qjob daemon (API server and job scheduler)\n\
         Requires={JOBS_UNIT}\n\
         After=network.target postgresql.service {JOBS_UNIT}\n\
         \n\
         [Service]\n\
         Type=notify\n\
         ExecStart={exec}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         RestartPreventExitStatus=78\n\
         KillMode=mixed\n\
         StateDirectory=qjob\n\
         StateDirectoryMode=0700\n\
         TimeoutStopSec=30\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/usr/local/bin/qjob";
    const CGROUP: &str = "/sys/fs/cgroup/system.slice/qjob-jobs.service";

    fn default_args() -> Vec<String> {
        ["--host", "127.0.0.1", "--port", "8000"]
            .iter()
            .chain(&["--log-level", "info", "--poll-interval", "30"])
            .chain(&["--max-workers", "64"])
            .map(|s| (*s).to_owned())
            .collect()
    }

    /// The `key=value` lines of the unit, keyed by section.
    fn lines(unit: &str) -> Vec<(String, String)> {
        let mut section = String::new();
        let mut out = Vec::new();
        for line in unit.lines().filter(|l| !l.is_empty()) {
            if line.starts_with('[') {
                section = line.to_owned();
            } else {
                out.push((section.clone(), line.to_owned()));
            }
        }
        out
    }

    fn exec_start(unit: &str) -> &str {
        unit.lines()
            .find_map(|l| l.strip_prefix("ExecStart="))
            .unwrap()
    }

    #[test]
    fn jobs_unit_matches_the_design() {
        let unit = jobs_unit(Path::new(EXE));
        let expected = [
            (
                "[Unit]",
                "Description=qjob job container (cgroup for running jobs)",
            ),
            ("[Service]", "Type=notify"),
            ("[Service]", "ExecStart=/usr/local/bin/qjob internal hold"),
            ("[Service]", "Delegate=yes"),
            ("[Service]", "OOMPolicy=continue"),
            ("[Service]", "OOMScoreAdjust=-1000"),
            ("[Service]", "KillMode=control-group"),
            ("[Service]", "TimeoutStopSec=30"),
        ];
        let expected: Vec<_> = expected
            .iter()
            .map(|(s, l)| ((*s).to_owned(), (*l).to_owned()))
            .collect();
        assert_eq!(lines(&unit), expected);
        assert!(!unit.contains("[Install]"));
    }

    #[test]
    fn daemon_unit_matches_the_design() {
        let unit = daemon_unit(
            Path::new(EXE),
            Some(Path::new("/etc/qjob.env")),
            Path::new(CGROUP),
            &default_args(),
        );
        let expected = [
            (
                "[Unit]",
                "Description=qjob daemon (API server and job scheduler)",
            ),
            ("[Unit]", "Requires=qjob-jobs.service"),
            (
                "[Unit]",
                "After=network.target postgresql.service qjob-jobs.service",
            ),
            ("[Service]", "Type=notify"),
            (
                "[Service]",
                "ExecStart=/usr/local/bin/qjob --env-file /etc/qjob.env admin daemon \
                 --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service --host 127.0.0.1 \
                 --port 8000 --log-level info --poll-interval 30 --max-workers 64",
            ),
            ("[Service]", "Restart=on-failure"),
            ("[Service]", "RestartSec=5"),
            ("[Service]", "RestartPreventExitStatus=78"),
            ("[Service]", "KillMode=mixed"),
            ("[Service]", "StateDirectory=qjob"),
            ("[Service]", "StateDirectoryMode=0700"),
            ("[Service]", "TimeoutStopSec=30"),
            ("[Install]", "WantedBy=multi-user.target"),
        ];
        let expected: Vec<_> = expected
            .iter()
            .map(|(s, l)| ((*s).to_owned(), (*l).to_owned()))
            .collect();
        assert_eq!(lines(&unit), expected);
    }

    #[test]
    fn without_an_env_file_the_option_is_absent() {
        let unit = daemon_unit(Path::new(EXE), None, Path::new(CGROUP), &default_args());
        assert!(exec_start(&unit).starts_with("/usr/local/bin/qjob admin daemon "));
        assert!(!unit.contains("--env-file"));
    }

    #[test]
    fn the_job_cgroup_follows_the_cgroup_v2_mount() {
        assert_eq!(job_cgroup(Path::new("/sys/fs/cgroup")), Path::new(CGROUP));
        let hybrid = job_cgroup(Path::new("/sys/fs/cgroup/unified"));
        assert_eq!(
            hybrid,
            Path::new("/sys/fs/cgroup/unified/system.slice/qjob-jobs.service")
        );
        let unit = daemon_unit(Path::new(EXE), None, &hybrid, &default_args());
        assert!(exec_start(&unit).starts_with(
            "/usr/local/bin/qjob admin daemon --job-cgroup \
             /sys/fs/cgroup/unified/system.slice/qjob-jobs.service --host "
        ));
    }

    #[test]
    fn spaces_and_special_characters_are_quoted() {
        let unit = daemon_unit(
            Path::new("/opt/my qjob/100%/a$b/qjob"),
            Some(Path::new("/etc/q\"j$ob\\.env")),
            Path::new(CGROUP),
            &["--host".into(), "a b".into(), "--x".into(), String::new()],
        );
        assert_eq!(
            exec_start(&unit),
            "\"/opt/my qjob/100%%/a$b/qjob\" --env-file \"/etc/q\\\"j$$ob\\\\.env\" admin daemon \
             --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service --host \"a b\" --x \"\""
        );
        let jobs = jobs_unit(Path::new("/opt/my qjob/qjob"));
        assert_eq!(exec_start(&jobs), "\"/opt/my qjob/qjob\" internal hold");
    }

    #[test]
    fn a_newline_cannot_start_a_new_line() {
        let unit = jobs_unit(Path::new("/a\nExecStart=/bin/evil"));
        assert_eq!(
            unit.lines().filter(|l| l.starts_with("ExecStart=")).count(),
            1
        );
        assert!(!unit.lines().any(|l| l.starts_with("/bin/evil")));
        assert!(exec_start(&unit).contains("\\n"));
    }
}
