//! Daemon settings, filled in by the command line.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Certificate and private key for HTTPS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsFiles {
    /// PEM certificate chain.
    pub cert: PathBuf,
    /// PEM private key.
    pub key: PathBuf,
}

/// Everything the daemon needs to start. Not `Debug`: `db_url` may hold a password.
#[derive(Clone)]
pub struct DaemonConfig {
    /// Database URL (`QJOB_DB_URL`).
    pub db_url: String,
    /// Connection pool size; default [`Self::DEFAULT_DB_POOL_SIZE`].
    pub db_pool_size: u32,
    /// Listen address; default [`Self::DEFAULT_HOST`].
    pub host: String,
    /// Listen port; default [`Self::DEFAULT_PORT`].
    pub port: u16,
    /// Serve HTTPS with these files; plain HTTP when `None`.
    pub tls: Option<TlsFiles>,
    /// Interval of the periodic scheduling pass; default [`Self::DEFAULT_POLL_INTERVAL`].
    pub poll_interval: Duration,
    /// Most jobs running at once; default [`Self::DEFAULT_MAX_WORKERS`].
    pub max_workers: usize,
    /// State directory holding the per-job directories.
    pub state_dir: PathBuf,
    /// Delegated cgroup for jobs; cgroups are not used when `None`.
    pub job_cgroup: Option<PathBuf>,
    /// Raw `QJOB_ADMIN_USERS`, comma separated.
    pub admin_users: Option<String>,
    /// Raw `QJOB_JOB_PATH`, the `PATH` given to every job when set.
    pub job_path: Option<String>,
    /// Entries of the env file that the daemon's environment lacks; jobs inherit them.
    pub env_file_vars: Vec<(String, String)>,
    /// Command that starts a supervisor; see [`Self::default_supervisor_cmd`].
    pub supervisor_cmd: Vec<OsString>,
    /// Command that looks at a submission's files as its user; see
    /// [`Inspector::default_command`](crate::inspect::Inspector::default_command).
    pub inspector_cmd: Vec<OsString>,
    /// Whether a token counts, on a connection from this host, only when the connecting
    /// process belongs to the token's user (`QJOB_PEER_CHECK`, on by default).
    pub peer_check: bool,
}

impl DaemonConfig {
    /// Default connection pool size.
    pub const DEFAULT_DB_POOL_SIZE: u32 = 5;
    /// Default listen address.
    pub const DEFAULT_HOST: &str = "127.0.0.1";
    /// Default listen port.
    pub const DEFAULT_PORT: u16 = 8000;
    /// Default interval of the periodic scheduling pass.
    pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(30);
    /// Default limit on jobs running at once.
    pub const DEFAULT_MAX_WORKERS: usize = 64;

    /// `[current executable, "internal", "supervise"]`.
    ///
    /// # Errors
    ///
    /// Returns an error if the path of the running executable cannot be read.
    pub fn default_supervisor_cmd() -> io::Result<Vec<OsString>> {
        Ok(vec![
            std::env::current_exe()?.into_os_string(),
            "internal".into(),
            "supervise".into(),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_cmd_runs_this_executable() {
        let cmd = DaemonConfig::default_supervisor_cmd().unwrap();
        assert_eq!(cmd[0], std::env::current_exe().unwrap().into_os_string());
        assert_eq!(cmd[1..], ["internal", "supervise"]);
    }
}
