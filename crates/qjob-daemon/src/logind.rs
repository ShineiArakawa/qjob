//! The effective `RemoveIPC` setting of systemd-logind.

use std::ffi::OsString;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// Longest time `busctl` may take.
const BUSCTL_TIMEOUT: Duration = Duration::from_secs(3);
/// `PATH` used when the daemon has none.
const FALLBACK_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Effective value of logind's `RemoveIPC`, or `None` when it cannot be determined.
pub async fn remove_ipc_enabled() -> Option<bool> {
    let stdout = run_limited(
        "busctl",
        &[
            "get-property",
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "RemoveIPC",
        ],
        BUSCTL_TIMEOUT,
    )
    .await?;
    parse_busctl_bool(&stdout)
}

/// Runs `program` with only `PATH` in its environment and returns its stdout on success.
///
/// The limit covers both the wait and the read; on timeout the child is killed.
async fn run_limited(program: &str, args: &[&str], limit: Duration) -> Option<String> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::from(FALLBACK_PATH));
    let child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let output = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Parses `busctl get-property` output for a boolean, e.g. `b true`.
#[must_use]
pub fn parse_busctl_bool(output: &str) -> Option<bool> {
    match output.trim().strip_prefix("b ")?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_busctl_bool_reads_booleans() {
        assert_eq!(parse_busctl_bool("b true\n"), Some(true));
        assert_eq!(parse_busctl_bool("b false"), Some(false));
        assert_eq!(parse_busctl_bool("x"), None);
        assert_eq!(parse_busctl_bool(""), None);
        assert_eq!(parse_busctl_bool("s \"true\""), None);
    }

    #[tokio::test]
    async fn timeout_kills_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
        let started = std::time::Instant::now();
        let result = run_limited("sh", &["-c", &script], Duration::from_millis(500)).await;
        assert_eq!(result, None);
        assert!(started.elapsed() < Duration::from_secs(5));
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let proc = std::path::PathBuf::from(format!("/proc/{}", pid.trim()));
        for _ in 0..50 {
            if !proc.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("child {} is still running", pid.trim());
    }

    #[tokio::test]
    async fn run_limited_returns_stdout() {
        let out = run_limited("sh", &["-c", "echo b true"], Duration::from_secs(5)).await;
        assert_eq!(out.as_deref(), Some("b true\n"));
        assert_eq!(
            run_limited("false", &[], Duration::from_secs(5)).await,
            None
        );
    }

    #[tokio::test]
    async fn remove_ipc_enabled_returns_promptly() {
        let result = tokio::time::timeout(Duration::from_secs(5), remove_ipc_enabled()).await;
        assert!(result.is_ok(), "remove_ipc_enabled took longer than 5 s");
    }
}
