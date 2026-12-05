//! The engine starts supervisors, records how their jobs ended and forwards cancellations.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, Instant};

use common::engine_setup::{
    CPUS, JOB_PATH, LIMIT, cancelling_job, current_user, deps, engine, engine_with, fake_dir,
    running_job, stop, wait_finished, wait_for_file,
};
use common::fake_supervisor::{Behavior, FINISHED_AT, Live, PEAK_MEM_MB};
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_daemon::engine::{CgroupRoot, Event, Outcome, PassError, decide};
use qjob_daemon::jobenv::log_paths;
use qjob_db::{
    JobRow, active_jobs, get_job, lock_job, lock_resources, mark_cancelling, update_resources,
};
use qjob_spawn::Credentials;
use qjob_supervisor::cgroup::Controllers;
use qjob_supervisor::protocol::{
    CgroupSpec, EndReason, JobResult, JobSpec, RESULT_FILE, read_json, write_json,
};
use rstest::rstest;
use sqlx::PgPool;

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
#[case::cancelling_after_walltime(
    JobStatus::Cancelling, Some(result(Some(-15), Some(EndReason::Walltime), 0)),
    JobStatus::Cancelled, None, Some(-15)
)]
#[case::cancelling_after_spawn_failure(
    JobStatus::Cancelling,
    Some(result(None, Some(EndReason::Spawn), 0)),
    JobStatus::Cancelled,
    None,
    None
)]
#[case::terminated_with_oom_kill(
    JobStatus::Running, Some(result(Some(-15), Some(EndReason::Terminated), 1)),
    JobStatus::Failed, Some(FailReason::Terminated), Some(-15)
)]
#[case::killed_by_oom(
    JobStatus::Running,
    Some(result(Some(-9), None, 1)),
    JobStatus::Failed,
    Some(FailReason::Oom),
    Some(-9)
)]
#[case::no_exit_code(
    JobStatus::Running,
    Some(result(None, None, 0)),
    JobStatus::Failed,
    None,
    None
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
    assert_eq!((&spec.log_stdout, &spec.log_stderr), (&stdout, &stderr));
    let stored = |path: PathBuf| Some(path.to_str().unwrap().to_owned());
    assert_eq!(
        (row.log_stdout, row.log_stderr),
        (stored(stdout), stored(stderr))
    );
    assert_eq!(spec.walltime_sec, Some(60));
    assert_eq!(spec.mem_limit_mb, None);
    assert_eq!(spec.credentials, None);
    assert_eq!(spec.cgroup, None);
    assert_eq!(spec.term_grace_sec, 10);

    let modes = fs::read_to_string(fake_dir(tmp.path()).join(format!("{}.modes", job.id)));
    assert_eq!(modes.unwrap(), "700\n600\n");
    let cwd = fs::read_to_string(fake_dir(tmp.path()).join(format!("{}.cwd", job.id)));
    assert_eq!(cwd.unwrap(), "/\n");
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

/// [`running_job`] for a user that does not exist, then marked cancelling.
async fn cancelling_job_of_nobody(pool: &PgPool, tmp: &Path) -> JobRow {
    let job = running_job(pool, tmp, |job| {
        job.username = "no-such-user-for-qjob-tests".into();
    })
    .await;
    let mut tx = pool.begin().await.unwrap();
    assert!(mark_cancelling(&mut tx, &job.id).await.unwrap());
    tx.commit().await.unwrap();
    get_job(pool, &job.id).await.unwrap().unwrap()
}

#[sqlx::test(migrations = false)]
async fn cancelled_job_that_cannot_start_is_cancelled(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = cancelling_job_of_nobody(&pool, tmp.path()).await;

    engine.launch(&job).await.unwrap();

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!((row.status, row.fail_reason), (JobStatus::Cancelled, None));
    assert!(row.finished_at.is_some());
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert_eq!(traces(tmp.path(), &job.id), Vec::<String>::new());
}

/// Fatal error of a launch that the host could not carry out.
fn host_failure(result: Result<(), PassError>) -> String {
    match result {
        Err(PassError::Fatal(error)) => format!("{error:#}"),
        other => panic!("expected a host failure, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn unwritable_state_dir_returns_the_job_to_the_queue(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let state = tmp.path().join("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    let launched = engine.launch(&job).await;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();

    let error = host_failure(launched);
    assert!(error.contains(job.id.as_str()), "{error}");
    assert!(error.contains("state/jobs"), "{error}");
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Queued);
    assert_eq!((row.assigned_cpus, row.assigned_gpus), (vec![], vec![]));
    assert_eq!(
        (row.started_at, row.log_stdout, row.log_stderr),
        (None, None, None)
    );
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert_eq!(traces(tmp.path(), &job.id), Vec::<String>::new());
    assert!(!state.join("jobs").exists());
}

#[sqlx::test(migrations = false)]
async fn cancelled_job_is_not_requeued_after_a_host_failure(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut deps = deps(&pool, tmp.path(), Behavior::Exit(0));
    deps.supervisor_cmd = vec![tmp.path().join("no-such-supervisor").into_os_string()];
    let (mut engine, _handle) = engine_with(deps);
    let job = cancelling_job(&pool, tmp.path()).await;

    host_failure(engine.launch(&job).await);

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!((row.status, row.fail_reason), (JobStatus::Cancelled, None));
    assert!(!engine.job_dir(&job.id).exists());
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

#[sqlx::test(migrations = false)]
async fn cancellation_during_collect_wins(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    wait_for_file(&engine.job_dir(&job.id).join(RESULT_FILE)).await;

    let mut tx = pool.begin().await.unwrap();
    lock_job(&mut tx, &job.id).await.unwrap().unwrap();
    let id = job.id.clone();
    let collecting = tokio::spawn(async move { engine.collect(&id).await });
    wait_for_lock_waiter(&pool).await;
    assert!(mark_cancelling(&mut tx, &job.id).await.unwrap());
    tx.commit().await.unwrap();
    tokio::time::timeout(LIMIT, collecting)
        .await
        .expect("collect did not finish")
        .unwrap()
        .unwrap();

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.exit_code, Some(0));
}

/// Waits until a session of this test's database waits for a lock.
async fn wait_for_lock_waiter(pool: &PgPool) {
    let deadline = Instant::now() + LIMIT;
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "nothing waits for the row lock");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// Exit events

/// Writes a successful `result.json` into `dir`, creating it.
fn write_success(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let mut success = result(Some(0), None, 0);
    success.finished_at = finished_at();
    write_json(dir, RESULT_FILE, &success).unwrap();
}

#[sqlx::test(migrations = false)]
async fn exit_of_an_unknown_job_is_ignored(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (engine, handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = engine.job_dir(&job.id);
    write_success(&dir);

    let run = tokio::spawn(engine.run());
    handle.send(Event::SupervisorExited(job.id.clone()));
    stop(&handle, run).await;

    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Running);
    assert!(dir.join(RESULT_FILE).exists());
}

#[sqlx::test(migrations = false)]
async fn repeated_exit_is_ignored(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let dir = engine.job_dir(&job.id);
    let run = tokio::spawn(engine.run());
    assert_eq!(wait_finished(&pool, &job.id).await.status, JobStatus::Done);
    let deadline = Instant::now() + LIMIT;
    while dir.exists() {
        assert!(
            Instant::now() < deadline,
            "the job directory was not removed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // A second collect would remove this directory as the leftover of a finalised job.
    write_success(&dir);
    handle.send(Event::SupervisorExited(job.id.clone()));
    stop(&handle, run).await;

    assert!(dir.join(RESULT_FILE).exists());
    assert_eq!(
        get_job(&pool, &job.id).await.unwrap().unwrap().status,
        JobStatus::Done
    );
}

#[sqlx::test(migrations = false)]
async fn unreadable_result_is_retried(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::Exit(0));
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = engine.job_dir(&job.id);
    // A directory in its place makes the read fail (EISDIR), as a passing I/O error would.
    fs::create_dir_all(dir.join(RESULT_FILE)).unwrap();

    assert!(engine.collect(&job.id).await.is_err());
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    assert!(dir.join(RESULT_FILE).is_dir());
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Running);

    fs::remove_dir(dir.join(RESULT_FILE)).unwrap();
    write_success(&dir);
    engine.retry_pending().await;
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(!dir.exists());
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Done);
    assert_eq!(row.finished_at, Some(finished_at()));
}

#[sqlx::test(migrations = false)]
async fn exit_report_for_a_live_supervisor_watches_again(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&job).await.unwrap();
    let dir = engine.job_dir(&job.id);
    let live = Live::wait(&fake_dir(tmp.path()), job.id.as_str()).await;

    // What the engine does when a watcher whose wait failed reports an exit.
    engine.collect(&job.id).await.unwrap();
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    let row = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(row.status, JobStatus::Running);
    assert!(dir.exists());
    assert!(live.is_alive());

    let run = tokio::spawn(engine.run());
    live.terminate();
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Terminated));
    assert_eq!(row.exit_code, Some(-15));
    assert!(!dir.exists());
}
