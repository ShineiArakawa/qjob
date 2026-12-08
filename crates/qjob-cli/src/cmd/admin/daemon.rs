//! `qjob admin daemon`.

use std::ffi::OsString;
use std::io::{IsTerminal, stderr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use qjob_daemon::config::TlsFiles;
use qjob_daemon::inspect::Inspector;
use qjob_daemon::{DaemonConfig, DaemonError, EXIT_CONFIG};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

use super::{MISSING_DB_URL, db_url_from};
use crate::cli::DaemonArgs;
use crate::env::Env;
use crate::style;

/// How long the runtime may take to drop its tasks once the daemon has returned.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(3);

/// Starts the daemon and returns its exit code: 0 after a clean stop, 78 for a configuration
/// error and 1 for any other failure.
pub fn run(args: &DaemonArgs, env: &Env) -> ExitCode {
    init_tracing(&args.log_level);
    let config = match build_config(
        args,
        |name| env.get(name),
        env.home(),
        nix::unistd::geteuid().is_root(),
    ) {
        Ok(config) => DaemonConfig {
            env_file_vars: env.file_only_vars(),
            ..config
        },
        Err(message) => {
            style::error(message);
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            style::error(format_args!("cannot start the async runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(qjob_daemon::run(config));
    // A task stuck in blocking work must not keep the process from ending.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(DaemonError::Config(message)) => {
            style::error(message);
            ExitCode::from(EXIT_CONFIG)
        }
        Err(error) => {
            style::error(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

/// Sends the logs to journald when started by systemd, else to stderr.
///
/// Nothing is logged here: the settings, which include the database URL, are not read yet.
fn init_tracing(log_level: &str) {
    let level = if log_level == "warning" {
        "warn"
    } else {
        log_level
    };
    let filter = EnvFilter::new(format!(
        "{level},sqlx=warn,hyper=warn,hyper_util=warn,rustls=warn"
    ));
    let journald = std::env::var_os("JOURNAL_STREAM")
        .is_some()
        .then(tracing_journald::layer)
        .and_then(Result::ok);
    let registry = tracing_subscriber::registry().with(filter);
    let result = match journald {
        Some(layer) => registry.with(layer).try_init(),
        None => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(stderr)
                    .with_ansi(stderr().is_terminal()),
            )
            .try_init(),
    };
    drop(result);
}

/// Builds the daemon's settings from the options, then `lookup`, then the defaults.
///
/// `home` and `is_root` decide the default state directory. The message is for a
/// configuration error.
fn build_config(
    args: &DaemonArgs,
    lookup: impl Fn(&str) -> Option<OsString>,
    home: Option<PathBuf>,
    is_root: bool,
) -> Result<DaemonConfig, String> {
    let text = |name: &str| {
        lookup(name)
            .map(|v| v.to_string_lossy().into_owned())
            .filter(|v| !v.is_empty())
    };
    let path = |name: &str| lookup(name).filter(|v| !v.is_empty()).map(PathBuf::from);

    let db_url = db_url_from(&lookup).ok_or(MISSING_DB_URL)?;
    let db_pool_size = match text("QJOB_DB_POOL_SIZE") {
        None => DaemonConfig::DEFAULT_DB_POOL_SIZE,
        Some(value) => value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|size| *size > 0)
            .ok_or_else(|| {
                format!("QJOB_DB_POOL_SIZE must be a positive integer, got {value:?}.")
            })?,
    };
    let state_dir = match args.state_dir.clone().or_else(|| path("QJOB_STATE_DIR")) {
        Some(dir) => dir,
        None if is_root => PathBuf::from("/var/lib/qjob"),
        None => path("XDG_STATE_HOME")
            .filter(|base| base.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/state")))
            .map(|base| base.join("qjob"))
            .ok_or("Cannot find the home directory; set QJOB_STATE_DIR or --state-dir.")?,
    };
    let tls = match (
        args.tls_cert.clone().or_else(|| path("QJOB_TLS_CERT")),
        args.tls_key.clone().or_else(|| path("QJOB_TLS_KEY")),
    ) {
        (None, None) => None,
        (Some(cert), Some(key)) => Some(TlsFiles { cert, key }),
        (Some(_), None) => {
            return Err(
                "QJOB_TLS_KEY (--tls-key) is required with QJOB_TLS_CERT (--tls-cert).".into(),
            );
        }
        (None, Some(_)) => {
            return Err(
                "QJOB_TLS_CERT (--tls-cert) is required with QJOB_TLS_KEY (--tls-key).".into(),
            );
        }
    };
    let poll_interval = Duration::try_from_secs_f64(args.poll_interval)
        .ok()
        .filter(|interval| !interval.is_zero())
        .ok_or("--poll-interval is out of range.")?;
    let peer_check = match text("QJOB_PEER_CHECK") {
        None => true,
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => true,
            "off" | "0" | "false" | "no" => false,
            _ => return Err(format!("QJOB_PEER_CHECK must be on or off, got {value:?}.")),
        },
    };
    let no_executable = |e| format!("Cannot find the qjob executable: {e}");
    let supervisor_cmd = DaemonConfig::default_supervisor_cmd().map_err(no_executable)?;
    let inspector_cmd = Inspector::default_command().map_err(no_executable)?;
    Ok(DaemonConfig {
        db_url,
        db_pool_size,
        host: args.host.clone(),
        port: args.port,
        tls,
        poll_interval,
        max_workers: args.max_workers,
        state_dir,
        job_cgroup: args.job_cgroup.clone().or_else(|| path("QJOB_JOB_CGROUP")),
        admin_users: lookup("QJOB_ADMIN_USERS").map(|v| v.to_string_lossy().into_owned()),
        job_path: text("QJOB_JOB_PATH"),
        env_file_vars: Vec::new(),
        supervisor_cmd,
        inspector_cmd,
        peer_check,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use super::*;

    fn args() -> DaemonArgs {
        DaemonArgs {
            host: "127.0.0.1".into(),
            port: 8000,
            log_level: "info".into(),
            poll_interval: 30.0,
            max_workers: 64,
            state_dir: None,
            job_cgroup: None,
            tls_cert: None,
            tls_key: None,
        }
    }

    fn build(
        args: &DaemonArgs,
        vars: &[(&str, &str)],
        home: Option<&str>,
        root: bool,
    ) -> Result<DaemonConfig, String> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).into()))
            .collect();
        build_config(
            args,
            |name| vars.get(name).cloned(),
            home.map(Into::into),
            root,
        )
    }

    const URL: (&str, &str) = ("QJOB_DB_URL", "postgresql://u:pw@h/db");

    #[test]
    fn stopping_ends_well_before_systemd_kills_the_daemon() {
        let path = std::path::Path::new("/q");
        let unit = crate::units::daemon_unit(path, None, path, &[]);
        let limit: u64 = unit
            .lines()
            .find_map(|line| line.strip_prefix("TimeoutStopSec="))
            .unwrap()
            .parse()
            .unwrap();
        let longest = qjob_daemon::serve::STOP_TIMEOUT + RUNTIME_SHUTDOWN;
        assert!(
            longest <= Duration::from_secs(limit - 5),
            "{longest:?} of {limit} s"
        );
    }

    #[test]
    fn defaults() {
        let config = build(&args(), &[URL], Some("/home/a"), false).unwrap();
        assert_eq!(config.db_url, "postgresql://u:pw@h/db");
        assert_eq!(config.db_pool_size, 5);
        assert_eq!((config.host.as_str(), config.port), ("127.0.0.1", 8000));
        assert_eq!(config.poll_interval, Duration::from_secs(30));
        assert_eq!(config.max_workers, 64);
        assert_eq!(config.state_dir, PathBuf::from("/home/a/.local/state/qjob"));
        assert!(config.job_cgroup.is_none() && config.tls.is_none());
        assert!(config.admin_users.is_none() && config.job_path.is_none());
    }

    #[test]
    fn the_peer_check_is_on_unless_switched_off() {
        let check = |value: Option<&str>| {
            let vars: Vec<(&str, &str)> =
                value.map(|v| ("QJOB_PEER_CHECK", v)).into_iter().collect();
            build(
                &args(),
                &[&[URL], &vars[..]].concat(),
                Some("/home/a"),
                false,
            )
            .map(|config| config.peer_check)
        };
        assert_eq!(check(None), Ok(true));
        assert_eq!(check(Some("")), Ok(true));
        for on in ["on", "ON", "1", "true", "yes", " on "] {
            assert_eq!(check(Some(on)), Ok(true), "{on}");
        }
        for off in ["off", "Off", "0", "false", "no"] {
            assert_eq!(check(Some(off)), Ok(false), "{off}");
        }
        assert_eq!(
            check(Some("maybe")),
            Err("QJOB_PEER_CHECK must be on or off, got \"maybe\".".to_owned())
        );
    }

    #[test]
    fn the_state_directory_depends_on_the_user() {
        let state = |vars: &[(&str, &str)], root| {
            build(&args(), &[&[URL], vars].concat(), Some("/home/a"), root)
                .unwrap()
                .state_dir
        };
        assert_eq!(state(&[], true), PathBuf::from("/var/lib/qjob"));
        assert_eq!(
            state(&[("XDG_STATE_HOME", "/xdg")], false),
            PathBuf::from("/xdg/qjob")
        );
        assert_eq!(
            state(&[("XDG_STATE_HOME", "")], false),
            PathBuf::from("/home/a/.local/state/qjob")
        );
        assert_eq!(
            state(&[("QJOB_STATE_DIR", "/srv/q")], true),
            PathBuf::from("/srv/q")
        );
    }

    #[test]
    fn options_win_over_the_environment() {
        let mut given = args();
        given.state_dir = Some("/opt/state".into());
        given.job_cgroup = Some("/sys/fs/cgroup/jobs".into());
        let config = build(
            &given,
            &[
                URL,
                ("QJOB_STATE_DIR", "/env/state"),
                ("QJOB_JOB_CGROUP", "/env/cg"),
                ("QJOB_DB_POOL_SIZE", "9"),
                ("QJOB_ADMIN_USERS", "root,bob"),
                ("QJOB_JOB_PATH", "/usr/bin"),
                ("QJOB_DB_POOL_ENABLED", "false"),
                ("QJOB_DB_MAX_OVERFLOW", "x"),
            ],
            None,
            true,
        )
        .unwrap();
        assert_eq!(config.state_dir, PathBuf::from("/opt/state"));
        assert_eq!(config.job_cgroup, Some("/sys/fs/cgroup/jobs".into()));
        assert_eq!(config.db_pool_size, 9);
        assert_eq!(config.admin_users.as_deref(), Some("root,bob"));
        assert_eq!(config.job_path.as_deref(), Some("/usr/bin"));
        let empty = build(&args(), &[URL, ("QJOB_ADMIN_USERS", "")], None, true).unwrap();
        assert_eq!(empty.admin_users.as_deref(), Some(""));
    }

    #[test]
    fn a_relative_xdg_state_home_is_ignored() {
        let config = build(
            &args(),
            &[URL, ("XDG_STATE_HOME", "relative")],
            Some("/home/a"),
            false,
        )
        .unwrap();
        assert_eq!(config.state_dir, PathBuf::from("/home/a/.local/state/qjob"));
    }

    #[test]
    fn tls_comes_as_a_pair() {
        let mut given = args();
        given.tls_cert = Some("/c.pem".into());
        let error = build(&given, &[URL], Some("/h"), false).err().unwrap();
        assert!(error.contains("QJOB_TLS_KEY"), "{error}");
        let config = build(
            &given,
            &[URL, ("QJOB_TLS_KEY", "/k.pem")],
            Some("/h"),
            false,
        )
        .unwrap();
        let tls = config.tls.unwrap();
        assert_eq!((tls.cert, tls.key), ("/c.pem".into(), "/k.pem".into()));
    }

    #[test]
    fn configuration_errors_name_the_setting() {
        let missing = build(&args(), &[], Some("/h"), false).err().unwrap();
        assert!(missing.starts_with("QJOB_DB_URL must be set"), "{missing}");
        let empty = build(&args(), &[("QJOB_DB_URL", "")], Some("/h"), false);
        assert!(empty.is_err());
        for bad in ["0", "x", "-1"] {
            let error = build(
                &args(),
                &[URL, ("QJOB_DB_POOL_SIZE", bad)],
                Some("/h"),
                false,
            )
            .err()
            .unwrap();
            assert!(error.contains("QJOB_DB_POOL_SIZE"), "{error}");
        }
        let no_home = build(&args(), &[URL], None, false).err().unwrap();
        assert!(no_home.contains("QJOB_STATE_DIR"), "{no_home}");
    }
}
