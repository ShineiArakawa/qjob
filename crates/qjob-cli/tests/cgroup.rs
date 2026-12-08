//! Jobs in a delegated cgroup v2 (design §7.7, Appendix A).
//!
//! Each test creates a jobs unit `qjob-test-jobs-<run>-<random>` that runs `qjob internal
//! hold`, as `qjob-jobs.service` does, and starts the daemon with `--job-cgroup` on the unit's
//! cgroup and memory limits on. A process may move others into that cgroup only from below the
//! same service manager, so these tests run inside a unit of the user's manager. A plain
//! `cargo test` ignores them; `scripts/test-cgroup.sh` runs them with `--ignored`, sets
//! `QJOB_TEST_CGROUP` to the run's tag and stops the run's units if the run is cut short. The
//! root-only tests use the system manager instead and are run by hand.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::daemon::{TestDaemon, WAIT};
use nix::unistd::{Uid, User};
use qjob_api::job::JobSubmitRequest;
use qjob_api::resource::ResourceUpdateRequest;
use qjob_core::job::{FailReason, JobStatus};
use qjob_daemon::auth::generate_token;
use qjob_supervisor::cgroup::{SYS_FS_CGROUP, find_v2, format_cpu_list};
use sqlx::PgPool;

/// The run's tag, from `QJOB_TEST_CGROUP`.
fn run_tag() -> String {
    std::env::var("QJOB_TEST_CGROUP")
        .expect("QJOB_TEST_CGROUP is not set: run these tests through scripts/test-cgroup.sh")
}

/// `--user` unless running as root, which uses the system manager.
fn manager() -> &'static [&'static str] {
    if Uid::effective().is_root() {
        &[]
    } else {
        &["--user"]
    }
}

/// A transient unit holding a delegated cgroup for jobs; stopped when dropped.
struct JobsUnit {
    name: String,
    cgroup: PathBuf,
}

impl JobsUnit {
    /// Starts `qjob-test-jobs-<tag>-<random>`.
    fn start(tag: &str) -> Self {
        Self::start_named(&format!("qjob-test-jobs-{tag}-{}", &generate_token()[..12]))
    }

    /// Starts `<name>.service` running `qjob internal hold`; returns once the holder is ready.
    fn start_named(name: &str) -> Self {
        let mut unit = Self {
            name: name.to_owned(),
            cgroup: PathBuf::new(),
        };
        let status = Command::new("systemd-run")
            .args(manager())
            .args(["--quiet", "--collect", "--unit", name, "-p", "Delegate=yes"])
            .args(["--service-type=notify", "-p", "TimeoutSec=30"])
            .arg(env!("CARGO_BIN_EXE_qjob"))
            .args(["internal", "hold"])
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "systemd-run: {status}");
        let group = unit.show("ControlGroup");
        assert!(group.starts_with('/'), "{name} has no cgroup: {group:?}");
        let v2 = find_v2(Path::new(SYS_FS_CGROUP)).expect("the host has no cgroup v2 hierarchy");
        unit.cgroup = v2.mount.join(group.trim_start_matches('/'));
        unit
    }

    /// Whether the unit's cgroup has `controller`. systemd's hybrid setup leaves cgroup v2
    /// without controllers.
    fn has(&self, controller: &str) -> bool {
        fs::read_to_string(self.cgroup.join("cgroup.controllers"))
            .unwrap()
            .split_whitespace()
            .any(|name| name == controller)
    }

    /// Whether the unit's cgroup has the memory controller; says so when it has not, for a
    /// test that cannot run without it.
    fn limits_memory(&self) -> bool {
        let has = self.has("memory");
        if !has {
            eprintln!(
                "skipped: {} has no memory controller",
                self.cgroup.display()
            );
        }
        has
    }

    fn service(&self) -> String {
        format!("{}.service", self.name)
    }

    /// A property of the unit, as `systemctl show` prints it.
    fn show(&self, property: &str) -> String {
        let output = Command::new("systemctl")
            .args(manager())
            .args(["show", "--value", "--property", property])
            .arg(self.service())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Stops the unit and waits until it has stopped; harmless when it is gone.
    fn stop(&self) {
        let _ = Command::new("systemctl")
            .args(manager())
            .arg("stop")
            .arg(self.service())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// A file of the job's cgroup.
    fn job_file(&self, id: &str, file: &str) -> PathBuf {
        self.cgroup.join(format!("job-{id}")).join(file)
    }
}

impl Drop for JobsUnit {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The command line of process `pid`, NUL-separated; empty once it has gone.
fn cmdline(pid: &str) -> Vec<u8> {
    fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
}

/// The PIDs in a `cgroup.procs` file.
fn procs(path: &Path) -> Vec<u32> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

/// A daemon on the unit's cgroup, with memory limits on where the cgroup can enforce them.
async fn daemon(pool: &PgPool, unit: &JobsUnit) -> TestDaemon {
    let cgroup = unit.cgroup.to_str().unwrap();
    let daemon = TestDaemon::start_with(pool, &["--job-cgroup", cgroup], None).await;
    let has_memory = unit.has("memory");
    if has_memory {
        daemon
            .set_resources(&ResourceUpdateRequest {
                enforce_mem: Some(true),
                ..ResourceUpdateRequest::default()
            })
            .await;
    }
    let resources = daemon.client().resources().await.unwrap();
    assert_eq!(resources.mem_enforced, has_memory, "{resources:?}");
    let warning = format!(
        "the cpuset controller is not available in {cgroup}: CPU sets cannot be enforced by \
         the cgroup; jobs are only pinned by CPU affinity"
    );
    let warned = daemon.daemon_log().contains(&warning);
    assert_eq!(warned, !unit.has("cpuset"), "{}", daemon.log_tail());
    daemon
}

#[test]
#[ignore = "run scripts/test-cgroup.sh"]
fn holder_moves_into_subgroup() {
    let unit = JobsUnit::start(&run_tag());
    let holder = procs(&unit.cgroup.join("holder/cgroup.procs"));
    assert_eq!(holder, [unit.show("MainPID").parse::<u32>().unwrap()]);
    assert_eq!(procs(&unit.cgroup.join("cgroup.procs")), Vec::<u32>::new());
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn memory_limit_kills_the_job(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    if !unit.limits_memory() {
        return;
    }
    let daemon = daemon(&pool, &unit).await;
    // The sleep and the shell would outlive the OOM kill of python without `memory.oom.group`.
    let hog = "sleep 30 & echo $! > hog-sleep.pid
python3 -c 'x = bytearray(300 << 20); import time; time.sleep(30)'
wait";
    let hog = daemon.submit(hog, &["--mem", "64M"]).await;
    let calm = daemon.submit("sleep 5; echo ok", &["--mem", "64M"]).await;
    let failed = daemon.wait_status(&hog.id, JobStatus::Failed, WAIT).await;
    assert_eq!(failed.fail_reason, Some(FailReason::Oom), "{failed:?}");
    let ran = failed
        .finished_at
        .unwrap()
        .duration_since(failed.started_at.unwrap());
    assert!(
        ran.as_secs() < 20,
        "the whole job was not killed at once: {ran:?}"
    );
    let sleep = fs::read_to_string(daemon.work_dir().join("hog-sleep.pid")).unwrap();
    assert_ne!(cmdline(sleep.trim()), b"sleep\x0030\x00", "{sleep}");
    let done = daemon.wait_status(&calm.id, JobStatus::Done, WAIT).await;
    assert_eq!(done.exit_code, Some(0));
    assert!(done.started_at.unwrap() < failed.finished_at.unwrap());
    assert_eq!(daemon.log(&calm.id).await, "ok\n");
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn peak_memory_is_recorded(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    if !unit.limits_memory() {
        return;
    }
    let daemon = daemon(&pool, &unit).await;
    let script = "python3 -c 'x = bytearray(100 << 20); import time; time.sleep(8)'";
    let job = daemon.submit(script, &["--mem", "512M"]).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    let peak = done.peak_mem_mb.unwrap();
    assert!((100..=512).contains(&peak), "{peak} MB");
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn page_cache_does_not_inflate_the_peak(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    if !unit.limits_memory() {
        return;
    }
    let daemon = daemon(&pool, &unit).await;
    // Writes 1 GiB around the page cache (O_DIRECT, on the work directory's disk file system),
    // so no one has it cached, and reads it back: the cache this fills is charged to the job.
    // Prints the job cgroup's own `memory.peak`, which counts that cache.
    let script = r#"
dd if=/dev/zero of=page-cache.data bs=1M count=1024 oflag=direct status=none
cat page-cache.data > /dev/null
rm page-cache.data
cat "/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)/memory.peak""#;
    let job = daemon.submit(script, &["--mem", "256M"]).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    let cgroup_peak: u64 = daemon.log(&job.id).await.trim().parse().unwrap();
    assert!(
        cgroup_peak >= 200 << 20,
        "memory.peak is only {cgroup_peak}"
    );
    let peak = done.peak_mem_mb.unwrap();
    assert!(peak < 128, "{peak} MB");
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn escaped_processes_are_killed(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    let daemon = daemon(&pool, &unit).await;
    // Fails unless the sleep has left the job's process group and session before the job ends.
    let script = r#"
setsid sleep 300 &
pid=$!
echo "$pid" > escaped.pid
for _ in $(seq 100); do
    [ "$(tr '\0' ' ' < /proc/$pid/cmdline)" = "sleep 300 " ] && break
    sleep 0.05
done
[ "$(tr '\0' ' ' < /proc/$pid/cmdline)" = "sleep 300 " ] || exit 3
# Fields 5 and 6 of stat: process group and session.
[ "$(awk '{print $5}' /proc/$pid/stat)" != "$(awk '{print $5}' /proc/$$/stat)" ] || exit 4
[ "$(awk '{print $6}' /proc/$pid/stat)" != "$(awk '{print $6}' /proc/$$/stat)" ] || exit 5
exit 0"#;
    let job = daemon.submit(script, &[]).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert_eq!(done.exit_code, Some(0));
    let pid = fs::read_to_string(daemon.work_dir().join("escaped.pid")).unwrap();
    assert_ne!(
        cmdline(pid.trim()),
        b"sleep\x00300\x00",
        "the escaped process {pid} is still there"
    );
    assert!(!unit.cgroup.join(format!("job-{}", job.id)).exists());
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn a_job_that_keeps_forking_is_killed_whole(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    let daemon = daemon(&pool, &unit).await;
    // Ignores SIGTERM, as do its children, and keeps starting processes that leave its process
    // group: nothing but killing the cgroup ends it, and that while new processes appear.
    let script = r"
trap '' TERM
while :; do
    setsid sleep 300 &
    sleep 0.01
done";
    let job = daemon.submit(script, &[]).await;
    daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    daemon.supervisor_record(&job.id);
    let members = unit.job_file(&job.id, "cgroup.procs");
    daemon
        .wait_for("the job to start many processes", WAIT, || {
            procs(&members).len() > 30
        })
        .await;
    let before = procs(&members);
    daemon.client().cancel(&job.id).await.unwrap();
    daemon
        .wait_status(&job.id, JobStatus::Cancelled, WAIT)
        .await;
    assert!(!unit.cgroup.join(format!("job-{}", job.id)).exists());
    for pid in before {
        assert_ne!(cmdline(&pid.to_string()), b"sleep\x00300\x00", "{pid}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn limits_survive_daemon_restart(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    let mut daemon = daemon(&pool, &unit).await;
    let job = daemon.submit("sleep 30", &[]).await;
    daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    let record = daemon.supervisor_record(&job.id);
    let members = unit.job_file(&job.id, "cgroup.procs");
    let before = procs(&members);
    assert!(before.contains(&record.job_pid.unwrap()), "{before:?}");
    // Where the cgroup has the memory controller, the limit must stay as well.
    let limit = unit.job_file(&job.id, "memory.max");
    let limit_before = unit
        .has("memory")
        .then(|| fs::read_to_string(&limit).unwrap());
    if let Some(limit) = &limit_before {
        assert_eq!(limit.trim(), (1_u64 << 30).to_string());
    }
    daemon.restart().await;
    daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    assert_eq!(procs(&members), before);
    if let Some(before) = &limit_before {
        assert_eq!(&fs::read_to_string(&limit).unwrap(), before);
    }
    daemon.client().cancel(&job.id).await.unwrap();
    daemon
        .wait_status(&job.id, JobStatus::Cancelled, WAIT)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "run scripts/test-cgroup.sh"]
async fn stopping_the_jobs_unit_terminates_jobs(pool: PgPool) {
    let unit = JobsUnit::start(&run_tag());
    let mut daemon = daemon(&pool, &unit).await;
    let job = daemon.submit("sleep 60", &[]).await;
    daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    daemon.supervisor_record(&job.id);
    unit.stop();
    let status = daemon.wait_exit(WAIT).await;
    assert!(!status.success(), "{status}");
    let reason = format!("the job cgroup {} is gone", unit.cgroup.display());
    assert!(
        daemon.daemon_log().contains(&reason),
        "{}",
        daemon.log_tail()
    );
    let again = JobsUnit::start_named(&unit.name);
    assert_eq!(again.cgroup, unit.cgroup);
    daemon.restart().await;
    let failed = daemon.wait_status(&job.id, JobStatus::Failed, WAIT).await;
    assert_eq!(
        failed.fail_reason,
        Some(FailReason::Terminated),
        "{failed:?}"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires root"]
async fn cpuset_is_applied(pool: PgPool) {
    assert!(Uid::effective().is_root(), "run as root");
    let unit = JobsUnit::start("root");
    let daemon = daemon(&pool, &unit).await;
    let job = daemon.submit("sleep 30", &["--cpus", "2"]).await;
    let running = daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    daemon.supervisor_record(&job.id);
    assert_eq!(running.assigned_cpus.len(), 2);
    let cpus = fs::read_to_string(unit.job_file(&job.id, "cpuset.cpus")).unwrap();
    assert_eq!(cpus.trim(), format_cpu_list(&running.assigned_cpus));
    daemon.client().cancel(&job.id).await.unwrap();
    daemon
        .wait_status(&job.id, JobStatus::Cancelled, WAIT)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires root"]
async fn job_runs_as_its_owner(pool: PgPool) {
    assert!(Uid::effective().is_root(), "run as root");
    let owner = User::from_name("nobody").unwrap().unwrap();
    let unit = JobsUnit::start("root");
    let daemon = daemon(&pool, &unit).await;
    // Under /tmp, which the owner can reach whatever the checkout's permissions are.
    let work = tempfile::tempdir_in("/tmp").unwrap();
    std::os::unix::fs::chown(work.path(), Some(owner.uid.as_raw()), None).unwrap();
    let script = work.path().join("whoami.sh");
    fs::write(&script, "id -un\n").unwrap();
    let request = JobSubmitRequest {
        script_path: script.to_str().unwrap().to_owned(),
        workdir: Some(work.path().to_str().unwrap().to_owned()),
        overrides: Vec::new(),
    };
    let job = daemon
        .client_for(&owner.name)
        .await
        .submit(&request)
        .await
        .unwrap();
    assert_eq!(job.user, owner.name);
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert_eq!(daemon.log(&job.id).await, format!("{}\n", owner.name));
    for log in [done.log_stdout.unwrap(), done.log_stderr.unwrap()] {
        let meta = fs::metadata(&log).unwrap();
        assert_eq!(
            std::os::unix::fs::MetadataExt::uid(&meta),
            owner.uid.as_raw(),
            "{log}"
        );
    }
}
