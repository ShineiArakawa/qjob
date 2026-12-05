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
    let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::from(FALLBACK_PATH));
    let mut command = Command::new("busctl");
    command
        .args([
            "get-property",
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "RemoveIPC",
        ])
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(BUSCTL_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_busctl_bool(std::str::from_utf8(&output.stdout).ok()?)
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
    async fn remove_ipc_enabled_returns_promptly() {
        let result = tokio::time::timeout(Duration::from_secs(5), remove_ipc_enabled()).await;
        assert!(result.is_ok(), "remove_ipc_enabled took longer than 5 s");
    }
}
