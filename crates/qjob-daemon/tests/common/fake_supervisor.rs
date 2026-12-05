//! A shell script that stands in for `qjob internal supervise`.

use std::ffi::OsString;
use std::fs;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use qjob_spawn::{pidfd_open, pidfd_send_signal};

/// `started_at` of every result the fake writes.
pub const STARTED_AT: &str = "2026-01-02T03:04:00Z";
/// `finished_at` of every result the fake writes.
pub const FINISHED_AT: &str = "2026-01-02T03:04:05Z";
/// `peak_mem_mb` of every result the fake writes.
pub const PEAK_MEM_MB: u32 = 42;

/// How long the helpers wait before they give up.
const LIMIT: Duration = Duration::from_secs(20);

/// What the fake does after writing `supervisor.json`.
#[derive(Clone, Copy, Debug)]
pub enum Behavior {
    /// Writes a result with this exit code and exits.
    Exit(i32),
    /// Waits for SIGTERM, then writes a result with exit code -15 and exits.
    UntilTerm,
    /// Exits without a result.
    Vanish,
    /// Writes a truncated `result.json` and exits.
    Garbage,
    /// Records itself in `supervisor.json` as a supervisor of this boot, so that a restarted
    /// daemon re-attaches to it; waits until `<id>.release` exists in the fake's directory, then
    /// writes a result with exit code 0 and exits.
    UntilReleased,
}

const SCRIPT: &str = r#"set -u
job_dir="$1"
id="${job_dir##*/}"
here='@HERE@'
cp "$job_dir/spec.json" "$here/$id.spec.json"
stat -c '%a' "$job_dir" "$job_dir/spec.json" > "$here/$id.modes"
env > "$here/$id.env"
pwd -P > "$here/$id.cwd"
printf '{"boot_id":"fake","pid":%s,"start_time":0}' "$$" > "$job_dir/supervisor.json"
result() {
    printf '{"exit_code":%s,"started_at":"@STARTED@","finished_at":"@FINISHED@","reason":%s,"oom_kills":0,"peak_mem_mb":@PEAK@}' "$1" "$2" > "$job_dir/.result.tmp"
    mv "$job_dir/.result.tmp" "$job_dir/result.json"
}
ready() {
    echo "$$" > "$here/$id.pid.tmp"
    mv "$here/$id.pid.tmp" "$here/$id.pid"
}
"#;

const UNTIL_TERM: &str = r#"sleeper=
on_term() {
    [ -n "$sleeper" ] && kill "$sleeper" 2>/dev/null
    result -15 '"terminated"'
    exit 0
}
trap on_term TERM
ready
while :; do
    sleep 1 &
    sleeper=$!
    wait "$sleeper"
done
"#;

const UNTIL_RELEASED: &str = r#"read -r boot < /proc/sys/kernel/random/boot_id
stat=$(cat "/proc/$$/stat")
set -- ${stat##*") "}
shift 19
printf '{"boot_id":"%s","pid":%s,"start_time":%s}' "$boot" "$$" "$1" > "$job_dir/.supervisor.tmp"
mv "$job_dir/.supervisor.tmp" "$job_dir/supervisor.json"
ready
while [ ! -e "$here/$id.release" ]; do
    sleep 0.05
done
result 0 null
"#;

/// Writes the fake into `dir` and returns the command that runs it, for `supervisor_cmd`.
///
/// `/bin/sh` reads the script instead of executing it, so a copy of its write descriptor held
/// by a fork in another test thread cannot make the start fail with `ETXTBSY`.
///
/// Started for the job directory `<state>/jobs/<id>`, the fake leaves in `dir`: `<id>.spec.json`
/// (a copy of `spec.json`), `<id>.modes` (the octal modes of the job directory and of
/// `spec.json`), `<id>.env` (its own environment), `<id>.cwd` (its working directory) and, once
/// it handles signals, `<id>.pid`.
///
/// [`Behavior::UntilReleased`] ends once [`release`] has been called for its job.
pub fn fake_supervisor(dir: &Path, behavior: Behavior) -> Vec<OsString> {
    let here = dir.to_str().unwrap();
    assert!(!here.contains('\''), "{here}");
    let body = match behavior {
        Behavior::Exit(code) => format!("ready\nresult {code} null\n"),
        Behavior::UntilTerm => UNTIL_TERM.to_owned(),
        Behavior::UntilReleased => UNTIL_RELEASED.to_owned(),
        Behavior::Vanish => "ready\necho 'fake supervisor: vanishing' >&2\nexit 1\n".to_owned(),
        Behavior::Garbage => {
            "ready\nprintf '{\"exit_code\":0,\"fin' > \"$job_dir/result.json\"\n".to_owned()
        }
    };
    let script = SCRIPT
        .replace("@HERE@", here)
        .replace("@STARTED@", STARTED_AT)
        .replace("@FINISHED@", FINISHED_AT)
        .replace("@PEAK@", &PEAK_MEM_MB.to_string())
        + &body;
    let path = dir.join("fake-supervisor.sh");
    fs::write(&path, script).unwrap();
    vec!["/bin/sh".into(), path.into_os_string()]
}

/// Lets the [`Behavior::UntilReleased`] fake in `dir` started for job `id` finish.
pub fn release(dir: &Path, id: &str) {
    fs::write(dir.join(format!("{id}.release")), "").unwrap();
}

/// A fake supervisor that is ready for signals; sent SIGTERM when dropped, so that a test that
/// fails or times out leaves nothing running.
pub struct Live {
    pidfd: OwnedFd,
}

impl Live {
    /// Waits until the fake in `dir` started for job `id` has written its PID.
    ///
    /// Only for [`Behavior::UntilTerm`] and [`Behavior::UntilReleased`]: those fakes stay alive,
    /// so the PID is still their own.
    pub async fn wait(dir: &Path, id: &str) -> Self {
        let file = dir.join(format!("{id}.pid"));
        let deadline = Instant::now() + LIMIT;
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "the fake supervisor of {id} never got ready"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        Self {
            pidfd: pidfd_open(pid).unwrap(),
        }
    }

    /// Whether the process has not exited yet.
    pub fn is_alive(&self) -> bool {
        let mut fds = [PollFd::new(self.pidfd.as_fd(), PollFlags::POLLIN)];
        poll(&mut fds, PollTimeout::ZERO).unwrap() == 0
    }

    /// Sends SIGTERM; does nothing once the process has exited.
    pub fn terminate(&self) {
        let _ = pidfd_send_signal(self.pidfd.as_fd(), 15);
    }

    /// Waits until the process has exited.
    pub async fn exited(&self) {
        let deadline = Instant::now() + LIMIT;
        while self.is_alive() {
            assert!(
                Instant::now() < deadline,
                "the fake supervisor did not exit"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.terminate();
    }
}
