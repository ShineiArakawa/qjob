//! An engine over a test database, with its state directory and fake supervisor in a temporary
//! directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use qjob_core::job::{JobId, JobStatus};
use qjob_core::topology::Topology;
use qjob_daemon::engine::{Engine, EngineDeps, EngineHandle};
use qjob_daemon::jobenv::JobEnv;
use qjob_db::{
    Finalization, JobRow, NewJob, NewReservation, ReservationRow, finalize_job, get_job,
    insert_job, insert_reservation, lock_resources, mark_cancelling, mark_running,
    update_reservation,
};
use sqlx::PgPool;
use tokio::task::JoinHandle;

use super::fake_supervisor::{Behavior, fake_supervisor};

/// How long the helpers wait before they give up.
pub const LIMIT: Duration = Duration::from_secs(20);
/// CPUs that [`running_job`] assigns.
pub const CPUS: [u32; 2] = [0, 1];
/// GPUs that [`running_job`] assigns.
pub const GPUS: [u32; 2] = [1, 3];
/// The `PATH` jobs get.
pub const JOB_PATH: &str = "/usr/bin:/bin";

pub fn current_user() -> String {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .unwrap()
        .name
}

/// Where the fake supervisor and its traces live.
pub fn fake_dir(tmp: &Path) -> PathBuf {
    tmp.join("fake")
}

/// Dependencies with the state directory `tmp/state`, no cgroup and the fake supervisor.
///
/// Installs the log subscriber first, so that no engine logs before it is in place.
pub fn deps(pool: &PgPool, tmp: &Path, behavior: Behavior) -> EngineDeps {
    super::logs::install();
    let fake = fake_dir(tmp);
    fs::create_dir_all(&fake).unwrap();
    let state = tmp.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    EngineDeps {
        pool: pool.clone(),
        state_dir: state,
        cgroup: None,
        supervisor_cmd: fake_supervisor(&fake, behavior),
        host_topology: Topology::flat(4, &[0, 1, 2, 3]),
        env: JobEnv::new(Some(JOB_PATH.into()), false),
        drop_privileges: false,
        max_workers: 64,
        poll_interval: Duration::from_secs(30),
    }
}

pub fn engine_with(deps: EngineDeps) -> (Engine, EngineHandle) {
    let (handle, rx) = EngineHandle::channel();
    (Engine::new(deps, handle.clone(), rx), handle)
}

pub fn engine(pool: &PgPool, tmp: &Path, behavior: Behavior) -> (Engine, EngineHandle) {
    engine_with(deps(pool, tmp, behavior))
}

/// Inserts a queued job for the current user with `job.sh` in `tmp`: 2 CPUs, 2 GPUs, 512 MB.
pub async fn queued_job(pool: &PgPool, tmp: &Path, edit: impl FnOnce(&mut NewJob)) -> JobRow {
    let script = tmp.join("job.sh");
    fs::write(&script, "exit 0\n").unwrap();
    let mut job = NewJob {
        id: JobId::generate(),
        username: current_user(),
        name: Some("train".into()),
        script_path: script.to_str().unwrap().into(),
        workdir: None,
        req_cpus: 2,
        req_gpus: 2,
        req_mem_mb: 512,
        walltime_sec: Some(60),
        priority: 50,
        log_stdout: None,
        log_stderr: None,
    };
    edit(&mut job);
    insert_job(pool, &job).await.unwrap()
}

/// [`queued_job`], then marked running on [`CPUS`] and [`GPUS`].
pub async fn running_job(pool: &PgPool, tmp: &Path, edit: impl FnOnce(&mut NewJob)) -> JobRow {
    running_job_on(pool, tmp, &CPUS, &GPUS, None, edit).await
}

/// [`queued_job`], then marked running on `cpus` and `gpus` as started by `reservation`.
pub async fn running_job_on(
    pool: &PgPool,
    tmp: &Path,
    cpus: &[u32],
    gpus: &[u32],
    reservation: Option<i64>,
    edit: impl FnOnce(&mut NewJob),
) -> JobRow {
    let id = queued_job(pool, tmp, edit).await.id;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, cpus, gpus, Timestamp::now(), reservation)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    get_job(pool, &id).await.unwrap().unwrap()
}

/// Inserts reservation `lab` of the current user: active, without deadline, on GPUs 2–3, CPUs 4–7
/// and 4096 MB.
pub async fn reservation(pool: &PgPool, edit: impl FnOnce(&mut NewReservation)) -> ReservationRow {
    let mut new = NewReservation {
        name: "lab".into(),
        owner: current_user(),
        members: vec![current_user()],
        gpu_ids: vec![2, 3],
        cpu_ids: vec![4, 5, 6, 7],
        mem_mb: 4096,
        active: true,
        duration_sec: None,
        expires_at: None,
    };
    edit(&mut new);
    let mut tx = pool.begin().await.unwrap();
    lock_resources(&mut tx).await.unwrap();
    let row = insert_reservation(&mut tx, &new, Timestamp::now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    row
}

/// Overwrites a stored reservation with `row`.
pub async fn store_reservation(pool: &PgPool, row: &ReservationRow) {
    let mut tx = pool.begin().await.unwrap();
    lock_resources(&mut tx).await.unwrap();
    update_reservation(&mut tx, row).await.unwrap();
    tx.commit().await.unwrap();
}

/// Ends a job that no supervisor runs, as done.
pub async fn complete(pool: &PgPool, id: &JobId) {
    let done = Finalization {
        status: JobStatus::Done,
        fail_reason: None,
        exit_code: Some(0),
        finished_at: Timestamp::now(),
        peak_mem_mb: None,
    };
    assert!(finalize_job(pool, id, &done).await.unwrap());
}

/// [`running_job`], then marked cancelling.
pub async fn cancelling_job(pool: &PgPool, tmp: &Path) -> JobRow {
    let job = running_job(pool, tmp, |_| {}).await;
    let mut tx = pool.begin().await.unwrap();
    assert!(mark_cancelling(&mut tx, &job.id).await.unwrap());
    tx.commit().await.unwrap();
    let row = get_job(pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Cancelling);
    row
}

pub async fn wait_finished(pool: &PgPool, id: &JobId) -> JobRow {
    let deadline = Instant::now() + LIMIT;
    loop {
        let row = get_job(pool, id).await.unwrap().unwrap();
        if row.status.is_terminal() {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "job {id} is still {:?}",
            row.status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + LIMIT;
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Shuts the engine down and waits for `run` to return without an error.
pub async fn stop(handle: &EngineHandle, run: JoinHandle<anyhow::Result<()>>) {
    tokio::time::timeout(LIMIT, handle.shutdown())
        .await
        .expect("the engine did not stop");
    tokio::time::timeout(LIMIT, run)
        .await
        .expect("the engine kept running after it answered")
        .unwrap()
        .unwrap();
}
