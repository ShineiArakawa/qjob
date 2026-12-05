//! The engine starts supervisors, records how their jobs ended and forwards cancellations.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, Instant};

use common::fake_supervisor::{Behavior, FINISHED_AT, Live, PEAK_MEM_MB, fake_supervisor};
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_core::topology::Topology;
use qjob_daemon::engine::{CgroupRoot, Engine, EngineDeps, EngineHandle, Outcome, decide};
use qjob_daemon::jobenv::{JobEnv, log_paths};
use qjob_db::{
    JobRow, NewJob, active_jobs, get_job, insert_job, lock_resources, mark_cancelling,
    mark_running, update_resources,
};
use qjob_spawn::Credentials;
use qjob_supervisor::cgroup::Controllers;
use qjob_supervisor::protocol::{
    CgroupSpec, EndReason, JobResult, JobSpec, RESULT_FILE, read_json,
};
use rstest::rstest;
use sqlx::PgPool;
use tokio::task::JoinHandle;

const LIMIT: Duration = Duration::from_secs(20);
const CPUS: [u32; 2] = [0, 1];
const GPUS: [u32; 2] = [1, 3];
const JOB_PATH: &str = "/usr/bin:/bin";

// decide: the final-state table of design §7.5

fn result(exit_code: Option<i32>, reason: Option<EndReason>, oom_kills: u64) -> JobResult {
    JobResult {
        exit_code,
        started_at: None,
        finished_at: Timestamp::UNIX_EPOCH,
        reason,
        oom_kills,
        peak_mem_mb: None,
        message: None,
    }
}

#[rstest]
#[case::cancelling_with_result(
    JobStatus::Cancelling, Some(result(Some(-15), None, 0)),
    JobStatus::Cancelled, None, Some(-15)
)]
#[case::cancelling_without_result(JobStatus::Cancelling, None, JobStatus::Cancelled, None, None)]
#[case::no_result(
    JobStatus::Running,
    None,
    JobStatus::Failed,
    Some(FailReason::Lost),
    None
)]
#[case::spawn(
    JobStatus::Running,
    Some(result(None, Some(EndReason::Spawn), 0)),
    JobStatus::Failed,
    Some(FailReason::Spawn),
    None
)]
#[case::walltime(
    JobStatus::Running, Some(result(Some(-15), Some(EndReason::Walltime), 0)),
    JobStatus::Failed, Some(FailReason::Walltime), Some(-15)
)]
#[case::terminated(
    JobStatus::Running, Some(result(Some(-15), Some(EndReason::Terminated), 0)),
    JobStatus::Failed, Some(FailReason::Terminated), Some(-15)
)]
#[case::oom(
    JobStatus::Running,
    Some(result(Some(137), None, 1)),
    JobStatus::Failed,
    Some(FailReason::Oom),
    Some(137)
)]
#[case::oom_but_success(
    JobStatus::Running,
    Some(result(Some(0), None, 1)),
    JobStatus::Done,
    None,
    Some(0)
)]
#[case::success(
    JobStatus::Running,
    Some(result(Some(0), None, 0)),
    JobStatus::Done,
    None,
    Some(0)
)]
#[case::failure(
    JobStatus::Running,
    Some(result(Some(2), None, 0)),
    JobStatus::Failed,
    None,
    Some(2)
)]
fn decide_follows_the_final_state_table(
    #[case] db_status: JobStatus,
    #[case] result: Option<JobResult>,
    #[case] status: JobStatus,
    #[case] fail_reason: Option<FailReason>,
    #[case] exit_code: Option<i32>,
) {
    assert_eq!(
        decide(db_status, result.as_ref()),
        Outcome {
            status,
            fail_reason,
            exit_code
        }
    );
}

// Helpers

fn current_user() -> String {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .unwrap()
        .name
}

fn fake_dir(tmp: &Path) -> PathBuf {
    tmp.join("fake")
}

fn deps(pool: &PgPool, tmp: &Path, behavior: Behavior) -> EngineDeps {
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

fn engine_with(deps: EngineDeps) -> (Engine, EngineHandle) {
    let (handle, rx) = EngineHandle::channel();
    (Engine::new(deps, handle.clone(), rx), handle)
}

fn engine(pool: &PgPool, tmp: &Path, behavior: Behavior) -> (Engine, EngineHandle) {
    engine_with(deps(pool, tmp, behavior))
}

/// Inserts a job for the current user with `job.sh` in `tmp`, marked running on [`CPUS`] and [`GPUS`].
async fn running_job(pool: &PgPool, tmp: &Path, edit: impl FnOnce(&mut NewJob)) -> JobRow {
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
    let id = insert_job(pool, &job).await.unwrap().id;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, &CPUS, &GPUS, Timestamp::now())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    get_job(pool, &id).await.unwrap().unwrap()
}

async fn wait_finished(pool: &PgPool, id: &JobId) -> JobRow {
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

async fn wait_for_file(path: &Path) {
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

/// Shuts the engine down and waits for `run` to return.
async fn stop(handle: &EngineHandle, run: JoinHandle<()>) {
    tokio::time::timeout(LIMIT, handle.shutdown())
        .await
        .expect("the engine did not stop");
    run.await.unwrap();
}

fn spec_copy(tmp: &Path, id: &JobId) -> JobSpec {
    read_json(&fake_dir(tmp), &format!("{id}.spec.json"))
        .unwrap()
        .expect("the fake supervisor never ran")
}

fn finished_at() -> Timestamp {
    FINISHED_AT.parse().unwrap()
}

/// Files the fake left for job `id`; empty when it never started.
fn traces(tmp: &Path, id: &JobId) -> Vec<String> {
    fs::read_dir(fake_dir(tmp))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(id.as_str()))
        .collect()
}

/// Runs a job with the fake to its end and returns the row.
async fn run_to_end(pool: &PgPool, tmp: &Path, behavior: Behavior) -> JobRow {
    let (mut engine, handle) = engine(pool, tmp, behavior);
    let job = running_job(pool, tmp, |_| {}).await;
    engine.launch(&job).await.unwrap();
    let run = tokio::spawn(engine.run());
    let row = wait_finished(pool, &job.id).await;
    stop(&handle, run).await;
    row
}

// Launch and finalisation

#[sqlx::test(migrations = false)]
async fn exit_zero_becomes_done(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = engine.job_dir(&job.id);
    assert_eq!(dir, tmp.path().join("state/jobs").join(job.id.as_str()));

    engine.launch(&job).await.unwrap();
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    let run = tokio::spawn(engine.run());
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;

    assert_eq!(row.status, JobStatus::Done);
    assert_eq!(row.fail_reason, None);
    assert_eq!(row.exit_code, Some(0));
    assert_eq!(row.finished_at, Some(finished_at()));
    assert_eq!(row.peak_mem_mb, Some(PEAK_MEM_MB));
    assert!(active_jobs(&pool).await.unwrap().is_empty());
    assert!(!dir.exists());

    let spec = spec_copy(tmp.path(), &job.id);
    let script = PathBuf::from(&job.script_path);
    let (stdout, stderr) = log_paths(&script, job.id.as_str());
    assert_eq!(spec.job_id, job.id.as_str());
    assert_eq!(spec.script_path, script);
    assert_eq!(spec.workdir, tmp.path().canonicalize().unwrap());
    assert_eq!(spec.cpus, CPUS);
    assert_eq!(spec.env["QJOB_JOB_ID"], job.id.as_str());
    assert_eq!(spec.env["QJOB_JOB_NAME"], "train");
    assert_eq!(spec.env["CUDA_VISIBLE_DEVICES"], "1,3");
    assert_eq!(spec.env["PATH"], JOB_PATH);
    assert_eq!((spec.log_stdout, spec.log_stderr), (stdout, stderr));
    assert_eq!(spec.walltime_sec, Some(60));
    assert_eq!(spec.mem_limit_mb, None);
    assert_eq!(spec.credentials, None);
    assert_eq!(spec.cgroup, None);
    assert_eq!(spec.term_grace_sec, 10);

    let modes = fs::read_to_string(fake_dir(tmp.path()).join(format!("{}.modes", job.id)));
    assert_eq!(modes.unwrap(), "700\n600\n");
    let jobs = fs::metadata(tmp.path().join("state/jobs")).unwrap();
    assert_eq!(jobs.permissions().mode() & 0o777, 0o700);
}

#[sqlx::test(migrations = false)]
async fn nonzero_becomes_failed(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let row = run_to_end(&pool, tmp.path(), Behavior::Exit(1)).await;
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, None);
    assert_eq!(row.exit_code, Some(1));
    assert_eq!(row.finished_at, Some(finished_at()));
}

#[sqlx::test(migrations = false)]
async fn vanished_supervisor_is_lost(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let before = Timestamp::now();
    let row = run_to_end(&pool, tmp.path(), Behavior::Vanish).await;
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Lost));
    assert_eq!(row.exit_code, None);
    assert!(row.finished_at.unwrap() >= before);
    assert_eq!(row.peak_mem_mb, None);
}

#[sqlx::test(migrations = false)]
async fn garbage_result_is_lost(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let row = run_to_end(&pool, tmp.path(), Behavior::Garbage).await;
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Lost));
    assert_eq!(row.exit_code, None);
}

#[sqlx::test(migrations = false)]
async fn paths_from_the_row_and_a_path_only_supervisor(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    let (out, err) = (tmp.path().join("my.out"), tmp.path().join("my.err"));
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |job| {
        job.workdir = Some(work.to_str().unwrap().into());
        job.log_stdout = Some(out.to_str().unwrap().into());
        job.log_stderr = Some(err.to_str().unwrap().into());
    })
    .await;
    engine.launch(&job).await.unwrap();
    let run = tokio::spawn(engine.run());
    wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;

    let spec = spec_copy(tmp.path(), &job.id);
    assert_eq!(spec.workdir, work);
    assert_eq!((spec.log_stdout, spec.log_stderr), (out, err));

    let env = fs::read_to_string(fake_dir(tmp.path()).join(format!("{}.env", job.id))).unwrap();
    let shell_own = ["PWD", "OLDPWD", "SHLVL", "_"];
    let names: BTreeSet<&str> = env
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .filter(|name| !shell_own.contains(name))
        .collect();
    assert_eq!(names, BTreeSet::from(["PATH"]), "{env}");
    let path = std::env::var("PATH").unwrap();
    assert!(env.lines().any(|line| line == format!("PATH={path}")));
}

#[sqlx::test(migrations = false)]
async fn settings_reach_the_spec(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let cgroup = tmp.path().join("cgroup");
    fs::create_dir_all(cgroup.join("supervisor")).unwrap();
    let procs = cgroup.join("supervisor/cgroup.procs");
    fs::write(&procs, "").unwrap();
    let mut deps = deps(&pool, tmp.path(), Behavior::Exit(0));
    deps.cgroup = Some(CgroupRoot {
        path: cgroup.clone(),
        controllers: Controllers {
            cpuset: true,
            memory: true,
        },
    });
    deps.drop_privileges = true;
    let (mut engine, handle) = engine_with(deps);

    let enforced = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&enforced).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut resources = lock_resources(&mut tx).await.unwrap();
    resources.enforce_mem = false;
    update_resources(&mut tx, &resources).await.unwrap();
    tx.commit().await.unwrap();
    let unenforced = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&unenforced).await.unwrap();
    let run = tokio::spawn(engine.run());
    wait_finished(&pool, &enforced.id).await;
    wait_finished(&pool, &unenforced.id).await;
    stop(&handle, run).await;

    let me = qjob_daemon::jobenv::lookup_user(&current_user()).unwrap();
    let first = spec_copy(tmp.path(), &enforced.id);
    assert_eq!(first.mem_limit_mb, Some(512));
    assert_eq!(
        first.cgroup,
        Some(CgroupSpec {
            root: cgroup,
            cpuset: true,
            memory: true
        })
    );
    assert_eq!(
        first.credentials,
        Some(Credentials {
            uid: me.uid,
            gid: me.gid,
            groups: me.groups
        })
    );
    assert_eq!(spec_copy(tmp.path(), &unenforced.id).mem_limit_mb, None);
    // The supervisors moved themselves into `supervisor/` before exec.
    assert_eq!(fs::read_to_string(procs).unwrap(), "0");
}

#[sqlx::test(migrations = false)]
async fn unknown_user_is_spawn_failure(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |job| {
        job.username = "no-such-user-for-qjob-tests".into();
    })
    .await;
    let before = Timestamp::now();
    engine.launch(&job).await.unwrap();

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Spawn));
    assert_eq!(row.exit_code, None);
    assert!(row.finished_at.unwrap() >= before);
    assert!(active_jobs(&pool).await.unwrap().is_empty());
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(!engine.job_dir(&job.id).exists());
    assert_eq!(traces(tmp.path(), &job.id), Vec::<String>::new());
}

#[sqlx::test(migrations = false)]
async fn unwritable_state_dir_is_spawn_failure(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let state = tmp.path().join("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    engine.launch(&job).await.unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Spawn));
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert_eq!(traces(tmp.path(), &job.id), Vec::<String>::new());
}

// Cancellation and shutdown

#[sqlx::test(migrations = false)]
async fn cancel_sends_sigterm(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let live = Live::wait(&fake_dir(tmp.path()), job.id.as_str()).await;
    let run = tokio::spawn(engine.run());

    handle.cancel(JobId::generate());
    let mut tx = pool.begin().await.unwrap();
    assert!(mark_cancelling(&mut tx, &job.id).await.unwrap());
    tx.commit().await.unwrap();
    handle.cancel(job.id.clone());
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;

    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.fail_reason, None);
    assert_eq!(row.exit_code, Some(-15));
    assert_eq!(row.finished_at, Some(finished_at()));
    assert!(!live.is_alive());
}

#[sqlx::test(migrations = false)]
async fn shutdown_leaves_supervisors_running(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let dir = engine.job_dir(&job.id);
    let live = Live::wait(&fake_dir(tmp.path()), job.id.as_str()).await;
    let run = tokio::spawn(engine.run());

    stop(&handle, run).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(live.is_alive());
    assert!(!dir.join(RESULT_FILE).exists());

    live.terminate();
    live.exited().await;
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Running);
}

// Recording failures

/// Makes every update of `qjob.jobs` fail until [`allow_updates`].
async fn refuse_updates(pool: &PgPool) {
    sqlx::query(
        "CREATE FUNCTION qjob.refuse() RETURNS trigger LANGUAGE plpgsql \
         AS $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE UPDATE ON qjob.jobs \
         FOR EACH ROW EXECUTE FUNCTION qjob.refuse()",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn allow_updates(pool: &PgPool) {
    sqlx::query("DROP TRIGGER refuse ON qjob.jobs")
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn result_survives_database_outage(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    pool.close().await;
    let result = engine.job_dir(&job.id).join(RESULT_FILE);
    wait_for_file(&result).await;

    assert!(engine.collect(&job.id).await.is_err());
    assert!(result.exists());
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
}

#[sqlx::test(migrations = false)]
async fn pending_collect_is_retried(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let dir = engine.job_dir(&job.id);
    wait_for_file(&dir.join(RESULT_FILE)).await;

    refuse_updates(&pool).await;
    assert!(engine.collect(&job.id).await.is_err());
    engine.retry_pending().await;
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    assert!(dir.join(RESULT_FILE).exists());

    allow_updates(&pool).await;
    engine.retry_pending().await;
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(!dir.exists());
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Done);
    assert_eq!(row.finished_at, Some(finished_at()));
}

#[sqlx::test(migrations = false)]
async fn job_finalised_elsewhere_is_left_alone(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let dir = engine.job_dir(&job.id);
    wait_for_file(&dir.join(RESULT_FILE)).await;
    sqlx::query("UPDATE qjob.jobs SET status = 'cancelled', finished_at = now() WHERE id = $1")
        .bind(job.id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    engine.collect(&job.id).await.unwrap();
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.exit_code, None);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(!dir.exists());
}
