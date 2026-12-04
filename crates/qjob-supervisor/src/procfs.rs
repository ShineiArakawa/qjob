//! `/proc` helpers for telling whether a recorded process is still the same one.

use std::io;

/// Returns the kernel boot id (36 characters).
///
/// # Errors
/// Fails if `/proc/sys/kernel/random/boot_id` cannot be read.
pub fn boot_id() -> io::Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned())
}

/// Returns field 22 (start time in clock ticks since boot) of `/proc/<pid>/stat`.
///
/// A process that does not exist, or vanishes while being read, yields `Ok(None)`.
///
/// # Errors
/// Fails on other I/O errors or if the file is malformed.
pub fn process_start_time(pid: u32) -> io::Result<Option<u64>> {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => parse_start_time(&text).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(3) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Parses the start time from `stat` text; the command name may contain spaces and `)`.
fn parse_start_time(text: &str) -> io::Result<u64> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed /proc stat");
    let rest = &text[text.rfind(')').ok_or_else(bad)? + 1..];
    // `rest` begins at field 3 (state), so field 22 is the 20th entry.
    rest.split_ascii_whitespace()
        .nth(19)
        .and_then(|f| f.parse().ok())
        .ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAIL: &str = "S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";

    #[test]
    fn parses_plain_and_awkward_command_names() {
        for comm in ["bash", "a b", "a b) c", "(x) (y)", ""] {
            let line = format!("1234 ({comm}) {TAIL}\n");
            assert_eq!(parse_start_time(&line).unwrap(), 987_654, "{comm:?}");
        }
    }

    #[test]
    fn rejects_malformed_text() {
        for text in ["", "1234 (bash", "1234 (bash) S 1 2"] {
            assert_eq!(
                parse_start_time(text).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn procfs_identifies_processes() {
        let me = std::process::id();
        let t = process_start_time(me).unwrap().expect("self exists");
        assert_eq!(process_start_time(me).unwrap(), Some(t));
        assert_eq!(process_start_time(u32::MAX - 1).unwrap(), None);
        assert_eq!(boot_id().unwrap().len(), 36);
    }
}
