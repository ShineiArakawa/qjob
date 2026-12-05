//! The job endpoints: submit, list, get, cancel and log.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::engine_setup::{current_user, reservation, store_reservation};
use common::{TestApp, assert_problem, issue_token};
use jiff::{SignedDuration, Timestamp};
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_daemon::engine::Event;
use qjob_daemon::inspect::Inspector;
use qjob_daemon::logs::{LogError, read_tail};
use qjob_db::{
    Finalization, JobRow, NewJob, ReservationRow, finalize_job, get_job, insert_job,
    lock_resources, mark_running, update_resources,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;

const MISSING_ID: &str = "000000000000";

/// Inserts a queued job of alice, migrating first; `edit` changes the defaults.
async fn persist(pool: &PgPool, edit: impl FnOnce(&mut NewJob)) -> JobRow {
    let mut job = NewJob {
        id: JobId::generate(),
        username: "alice".into(),
        name: Some("test-job".into()),
        script_path: "/tmp/job.sh".into(),
        workdir: None,
        req_cpus: 1,
        req_gpus: 0,
        req_mem_mb: 512,
        walltime_sec: None,
        priority: 50,
        log_stdout: None,
        log_stderr: None,
    };
    edit(&mut job);
    qjob_db::migrate(pool).await.unwrap();
    insert_job(pool, &job).await.unwrap()
}

async fn set_status(pool: &PgPool, id: &JobId, status: &str) {
    sqlx::query("UPDATE qjob.jobs SET status = $2 WHERE id = $1")
        .bind(id.as_str())
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

async fn set_submitted_at(pool: &PgPool, id: &JobId, at: &str) {
    sqlx::query("UPDATE qjob.jobs SET submitted_at = $2::timestamptz WHERE id = $1")
        .bind(id.as_str())
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
}

async fn set_log(pool: &PgPool, id: &JobId, stream: &str, path: &Path) {
    let sql = match stream {
        "stdout" => "UPDATE qjob.jobs SET log_stdout = $2 WHERE id = $1",
        "stderr" => "UPDATE qjob.jobs SET log_stderr = $2 WHERE id = $1",
        _ => panic!("unknown stream"),
    };
    sqlx::query(sql)
        .bind(id.as_str())
        .bind(path.to_str().unwrap())
        .execute(pool)
        .await
        .unwrap();
}

async fn set_resources(
    pool: &PgPool,
    cpus: u32,
    gpu_ids: &[u32],
    mem_mb: u32,
    max_walltime_sec: Option<u32>,
) {
    qjob_db::migrate(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut row = lock_resources(&mut tx).await.unwrap();
    row.total_cpus = cpus;
    row.gpu_ids = gpu_ids.to_vec();
    row.total_mem_mb = mem_mb;
    row.max_walltime_sec = max_walltime_sec;
    update_resources(&mut tx, &row).await.unwrap();
    tx.commit().await.unwrap();
}

fn script(dir: &TempDir, content: &str) -> String {
    let path = dir.path().join("job.sh");
    fs::write(&path, content).unwrap();
    path.to_str().unwrap().to_owned()
}

type Reply = (StatusCode, axum::http::HeaderMap, Value);

async fn submit(app: &mut TestApp, body: Value) -> Reply {
    let token = app.alice.clone();
    app.call(Method::POST, "/jobs", Some(&token), Some(body))
        .await
}

async fn get_as(app: &mut TestApp, method: Method, path: &str, token: &str) -> Reply {
    app.call(method, path, Some(token), None).await
}

async fn alice_get(app: &mut TestApp, path: &str) -> Reply {
    let token = app.alice.clone();
    get_as(app, Method::GET, path, &token).await
}

fn assert_no_event(app: &mut TestApp) {
    assert!(app.events.try_recv().is_err(), "no event expected");
}

fn names(body: &Value) -> Vec<&str> {
    body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["name"].as_str().unwrap())
        .collect()
}

// TestSubmitJob

#[sqlx::test(migrations = false)]
async fn submit_returns_201(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\npython x.py\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body["id"].is_string());
    assert_eq!(body["status"], "queued");
    assert_eq!(body["user"], "alice");
}

#[sqlx::test(migrations = false)]
async fn submit_reflects_directives(pool: PgPool) {
    set_resources(&pool, 4, &[0], 8192, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let text = "#!/bin/bash\n#QJOB --name my-job --cpus 4 --gpus 1\npython x.py\n";
    let (status, _, body) = submit(&mut app, json!({ "script_path": script(&dir, text) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "my-job");
    assert_eq!(body["req_cpus"], 4);
    assert_eq!(body["req_gpus"], 1);
    assert_eq!(body["user"], "alice");
}

#[sqlx::test(migrations = false)]
async fn submit_stores_the_workdir(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let workdir = dir.path().join("submit-dir");
    fs::create_dir(&workdir).unwrap();
    let workdir = workdir.canonicalize().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "python x.py\n"), "workdir": workdir }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["workdir"], workdir.to_str().unwrap());
}

#[sqlx::test(migrations = false)]
async fn submit_defaults_the_workdir_to_the_script_parent(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let path = script(&dir, "python x.py\n");
    let (status, _, body) = submit(&mut app, json!({ "script_path": path })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["workdir"],
        dir.path().canonicalize().unwrap().to_str().unwrap()
    );
}

#[sqlx::test(migrations = false)]
async fn submit_missing_script_returns_404(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, headers, body) =
        submit(&mut app, json!({ "script_path": "/nonexistent/job.sh" })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Script not found: /nonexistent/job.sh",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_invalid_directive_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --cpus 0\npython x.py\n") }),
    )
    .await;
    let problem = common::expect_problem(status, &headers, &body, StatusCode::UNPROCESSABLE_ENTITY);
    assert_ne!(problem.detail, "");
}

#[sqlx::test(migrations = false)]
async fn submit_overrides_take_precedence(pool: PgPool) {
    set_resources(&pool, 4, &[], 8192, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let text = "#!/bin/bash\n#QJOB --name from-script --cpus 1 --mem 1G\npython x.py\n";
    let (status, _, body) = submit(
        &mut app,
        json!({
            "script_path": script(&dir, text),
            "overrides": ["--cpus", "4", "--mem", "8G", "--name", "from-cli"],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_cpus"], 4);
    assert_eq!(body["req_mem_mb"], 8192);
    assert_eq!(body["name"], "from-cli");
}

#[sqlx::test(migrations = false)]
async fn submit_invalid_override_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({
            "script_path": script(&dir, "#QJOB --cpus 2\npython x.py\n"),
            "overrides": ["--cpus", "0"],
        }),
    )
    .await;
    common::expect_problem(status, &headers, &body, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = false)]
async fn submit_name_with_a_control_character_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "#QJOB --name 'red\u{1b}[31m'\npython x.py\n",
            json!([]),
            r"Job name 'red\x1b[31m' contains a control character.",
        ),
        (
            "python x.py\n",
            json!(["--name", "nul\u{0}here"]),
            r"Job name 'nul\x00here' contains a control character.",
        ),
        (
            "python x.py\n",
            json!(["--name", "two\nlines"]),
            r"Job name 'two\nlines' contains a control character.",
        ),
    ];
    for (text, overrides, detail) in cases {
        let body = json!({ "script_path": script(&dir, text), "overrides": overrides });
        let (status, headers, body) = submit(&mut app, body).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    assert_no_event(&mut app);
    let (_, _, body) = alice_get(&mut app, "/jobs").await;
    assert_eq!(body["total"], 0, "{body}");

    // Only the name that is used counts.
    let text = "#QJOB --name 'red\u{1b}[31m'\npython x.py\n";
    let overrides = json!(["--name", "plain"]);
    let body = json!({ "script_path": script(&dir, text), "overrides": overrides });
    let (status, _, body) = submit(&mut app, body).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "plain");
}

/// Paths are printed in other users' terminals, like names.
#[sqlx::test(migrations = false)]
async fn submit_script_path_with_a_control_character_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let odd = base.join("red\u{1b}[31m");
    fs::create_dir(&odd).unwrap();
    let path = odd.join("job.sh");
    fs::write(&path, "python x.py\n").unwrap();
    // A harmless name that resolves to the odd one is refused as well.
    let link = base.join("plain.sh");
    symlink(&path, &link).unwrap();

    for given in [&path, &link] {
        let (status, headers, body) = submit(&mut app, json!({ "script_path": given })).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!(
                r"Script path '{}/red\x1b[31m/job.sh' contains a control character.",
                base.display()
            ),
        );
    }
    assert_no_event(&mut app);
    let (_, _, body) = alice_get(&mut app, "/jobs").await;
    assert_eq!(body["total"], 0, "{body}");
}

#[sqlx::test(migrations = false)]
async fn submit_workdir_with_a_control_character_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let odd = base.join("two\nlines");
    fs::create_dir(&odd).unwrap();
    let body = json!({ "script_path": script(&dir, "python x.py\n"), "workdir": odd });
    let (status, headers, body) = submit(&mut app, body).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        &format!(
            r"Working directory '{}/two\nlines' contains a control character.",
            base.display()
        ),
    );
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn submit_gpus_exceeding_the_contiguous_block_returns_422(pool: PgPool) {
    set_resources(&pool, 4, &[0, 2, 5], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 2\npython x.py\n") }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested GPU count 2 exceeds the largest block of consecutive GPU IDs (1) among the \
         managed GPU IDs [0, 2, 5]. Multi-GPU jobs are placed on consecutive GPU IDs only.",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_single_gpu_on_non_contiguous_ids_returns_201(pool: PgPool) {
    set_resources(&pool, 4, &[0, 2, 5], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 1\npython x.py\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 1);
}

#[sqlx::test(migrations = false)]
async fn submit_gpus_fitting_a_contiguous_block_returns_201(pool: PgPool) {
    set_resources(&pool, 4, &[0, 1, 3], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 2\npython x.py\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 2);
}

#[sqlx::test(migrations = false)]
async fn submit_contiguity_check_ignores_the_configured_order(pool: PgPool) {
    set_resources(&pool, 4, &[5, 4, 3], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 3\npython x.py\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 3);
}

#[sqlx::test(migrations = false)]
async fn submit_overrides_exceeding_the_contiguous_block_returns_422(pool: PgPool) {
    set_resources(&pool, 4, &[0, 2, 5], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({
            "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 1\npython x.py\n"),
            "overrides": ["--gpus", "2"],
        }),
    )
    .await;
    let problem = common::expect_problem(status, &headers, &body, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        problem
            .detail
            .contains("largest block of consecutive GPU IDs (1)")
    );
}

#[sqlx::test(migrations = false)]
async fn submit_zero_gpus_on_non_contiguous_ids_returns_201(pool: PgPool) {
    set_resources(&pool, 4, &[0, 2, 5], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 0\npython x.py\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 0);
}

#[sqlx::test(migrations = false)]
async fn submit_empty_gpu_config_reports_the_range_error(pool: PgPool) {
    set_resources(&pool, 4, &[], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#!/bin/bash\n#QJOB --gpus 1\npython x.py\n") }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested GPU count 1 is out of bounds (0\u{2013}0).",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_wakes_the_engine(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(&mut app, json!({ "script_path": script(&dir, "x\n") })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));
}

#[sqlx::test(migrations = false)]
async fn submit_refused_does_not_wake_the_engine(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, ..) = submit(&mut app, json!({ "script_path": "/nonexistent/job.sh" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn submit_checks_cpus_memory_and_walltime(pool: PgPool) {
    set_resources(&pool, 2, &[], 1024, Some(600)).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "#QJOB --cpus 3\n",
            "Requested CPU count 3 is out of bounds (1\u{2013}2).",
        ),
        (
            "#QJOB --mem 2G\n",
            "Requested memory 2048 MB is out of bounds (1\u{2013}1024 MB).",
        ),
        (
            "#QJOB --walltime 00:20:00\n",
            "Requested walltime 1200s exceeds the maximum allowed 600s.",
        ),
    ];
    for (text, detail) in cases {
        let (status, headers, body) =
            submit(&mut app, json!({ "script_path": script(&dir, text) })).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
}

#[sqlx::test(migrations = false)]
async fn submit_walltime_the_database_cannot_hold_returns_422(pool: PgPool) {
    set_resources(&pool, 2, &[], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let largest = "#QJOB --walltime 596523:14:07\n";
    let (status, _, body) = submit(&mut app, json!({ "script_path": script(&dir, largest) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["walltime_sec"], 2_147_483_647);

    let too_long = "#QJOB --walltime 596523:14:08\n";
    let (status, headers, body) =
        submit(&mut app, json!({ "script_path": script(&dir, too_long) })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested walltime 2147483648s exceeds the maximum allowed 2147483647s.",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_fills_in_the_maximum_walltime(pool: PgPool) {
    set_resources(&pool, 2, &[], 1024, Some(600)).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (_, _, body) = submit(&mut app, json!({ "script_path": script(&dir, "x\n") })).await;
    assert_eq!(body["walltime_sec"], 600);
    let (_, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --walltime 00:05:00\n") }),
    )
    .await;
    assert_eq!(body["walltime_sec"], 300);
}

#[sqlx::test(migrations = false)]
async fn submit_without_a_name_gets_two_words(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (_, _, body) = submit(&mut app, json!({ "script_path": script(&dir, "x\n") })).await;
    let name = body["name"].as_str().unwrap();
    let words: Vec<&str> = name.split('-').collect();
    assert_eq!(words.len(), 2, "{name}");
    assert!(words.iter().all(|w| !w.is_empty()));
}

/// A helper command standing in for `qjob internal inspect`: it prints the file `answer` of
/// `dir`, which is `answer` for now.
fn helper(dir: &TempDir, answer: &str) -> Vec<std::ffi::OsString> {
    use std::os::unix::fs::PermissionsExt;
    let file = dir.path().join("answer");
    fs::write(&file, answer).unwrap();
    let path = dir.path().join("helper");
    fs::write(&path, format!("#!/bin/sh\n/bin/cat '{}'\n", file.display())).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    vec![path.into_os_string()]
}

async fn app_with_helper(pool: PgPool, dir: &TempDir, answer: &str) -> TestApp {
    let inspector = Inspector::Helper {
        command: helper(dir, answer),
        drop_privileges: false,
    };
    TestApp::with_inspector(pool, inspector).await
}

/// A daemon that switches users sees the files only through its helper.
#[sqlx::test(migrations = false)]
async fn submit_takes_the_helper_answer(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let answer = r##"{"script":{"Ok":{"head":"#QJOB --name from-helper\n","resolved":"/seen/job.sh"}},"workdir":null}"##;
    let mut app = app_with_helper(pool, &dir, answer).await;
    // The path exists for no one; only the helper's answer counts.
    let (status, _, body) = submit(&mut app, json!({ "script_path": "/nonexistent/job.sh" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "from-helper");
    assert_eq!(body["script_path"], "/seen/job.sh");
    assert_eq!(body["workdir"], "/seen");
}

#[sqlx::test(migrations = false)]
async fn submit_reports_the_helper_faults(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            r#"{"script":{"Err":"Script not found: /s"},"workdir":{"Ok":"/w"}}"#,
            StatusCode::NOT_FOUND,
            "Script not found: /s",
        ),
        (
            r#"{"script":{"Ok":{"head":"","resolved":"/s"}},"workdir":{"Err":"not_found"}}"#,
            StatusCode::NOT_FOUND,
            "Working directory not found: ~/given",
        ),
        (
            r#"{"script":{"Ok":{"head":"","resolved":"/s"}},"workdir":{"Err":"not_a_directory"}}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
            "Working directory is not a directory: ~/given",
        ),
        (
            r#"{"script":{"Ok":{"head":"","resolved":"/s\n"}},"workdir":null}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
            r"Script path '/s\n' contains a control character.",
        ),
    ];
    let mut app = app_with_helper(pool, &dir, "").await;
    for (answer, expected, detail) in cases {
        fs::write(dir.path().join("answer"), answer).unwrap();
        let body = json!({ "script_path": "/s", "workdir": "~/given" });
        let (status, headers, body) = submit(&mut app, body).await;
        assert_problem(status, &headers, &body, expected, detail);
        assert_no_event(&mut app);
    }
}

#[sqlx::test(migrations = false)]
async fn submit_with_a_broken_helper_is_500(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let mut app = app_with_helper(pool, &dir, "nonsense").await;
    let (status, headers, body) = submit(&mut app, json!({ "script_path": "/s" })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error.",
    );
    assert_no_event(&mut app);
}

/// The helper runs as the submitting user, who must therefore have an account.
#[sqlx::test(migrations = false)]
async fn submit_as_a_user_without_an_account_is_403(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let inspector = Inspector::Helper {
        command: helper(&dir, "{}"),
        drop_privileges: true,
    };
    let mut app = TestApp::with_inspector(pool.clone(), inspector).await;
    let token = issue_token(&pool, "no-such-user-qjob-test").await;
    let body = json!({ "script_path": script(&dir, "python x.py\n") });
    let (status, headers, body) = app
        .call(Method::POST, "/jobs", Some(&token), Some(body))
        .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "User 'no-such-user-qjob-test' has no OS account.",
    );
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn submit_workdir_errors(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let path = script(&dir, "x\n");
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": path, "workdir": "/nonexistent/dir" }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Working directory not found: /nonexistent/dir",
    );
    let (status, headers, body) =
        submit(&mut app, json!({ "script_path": path, "workdir": path })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        &format!("Working directory is not a directory: {path}"),
    );
}

#[sqlx::test(migrations = false)]
async fn submit_checks_resources_before_the_workdir(pool: PgPool) {
    set_resources(&pool, 1, &[], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --cpus 2\n"), "workdir": "/nonexistent" }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested CPU count 2 is out of bounds (1\u{2013}1).",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_with_a_mistyped_body_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, ..) = submit(&mut app, json!({ "script_path": 5 })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, ..) = submit(&mut app, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = false)]
async fn jobs_need_a_token(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, ..) = app.call(Method::GET, "/jobs", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// TestListJobs

#[sqlx::test(migrations = false)]
async fn list_empty_initially(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = alice_get(&mut app, "/jobs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["jobs"], json!([]));
    assert_eq!(body["total"], 0);
    assert_eq!(body["limit"], 100);
    assert_eq!(body["offset"], 0);
}

#[sqlx::test(migrations = false)]
async fn list_returns_a_submitted_job(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    submit(&mut app, json!({ "script_path": script(&dir, "x\n") })).await;
    let (_, _, body) = alice_get(&mut app, "/jobs").await;
    assert_eq!(body["total"], 1);
}

/// Everyone may see everyone's jobs, so anyone may ask for one user's.
#[sqlx::test(migrations = false)]
async fn list_filter_by_user(pool: PgPool) {
    persist(&pool, |_| {}).await;
    persist(&pool, |j| j.username = "bob".into()).await;
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs?user=alice").await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["jobs"][0]["user"], "alice");
    let admin = app.admin.clone();
    for token in [app.alice.clone(), admin] {
        let (_, _, body) = get_as(&mut app, Method::GET, "/jobs?user=bob", &token).await;
        assert_eq!(body["total"], 1);
        assert_eq!(body["jobs"][0]["user"], "bob");
    }
    // The named user wins over `all_users`.
    let (_, _, body) = alice_get(&mut app, "/jobs?user=bob&all_users=true").await;
    assert_eq!(body["total"], 1);
}

/// Whose jobs "one's own" are is the server's answer, taken from the token: for an admin too.
#[sqlx::test(migrations = false)]
async fn list_shows_only_own_jobs_unless_all_users(pool: PgPool) {
    persist(&pool, |_| {}).await;
    persist(&pool, |j| j.username = "bob".into()).await;
    persist(&pool, |j| j.username = "boss".into()).await;
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    for (token, name) in [(app.alice.clone(), "alice"), (admin.clone(), "boss")] {
        let (_, _, body) = get_as(&mut app, Method::GET, "/jobs", &token).await;
        assert_eq!(body["total"], 1, "{name}");
        assert_eq!(body["jobs"][0]["user"], name);
    }
    for token in [app.alice.clone(), admin] {
        let (_, _, body) = get_as(&mut app, Method::GET, "/jobs?all_users=true", &token).await;
        assert_eq!(body["total"], 3);
    }
}

#[sqlx::test(migrations = false)]
async fn list_filter_by_state(pool: PgPool) {
    persist(&pool, |_| {}).await;
    let done = persist(&pool, |_| {}).await;
    set_status(&pool, &done.id, "done").await;
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs?state=queued").await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["jobs"][0]["status"], "queued");
}

#[sqlx::test(migrations = false)]
async fn list_filter_by_multiple_states(pool: PgPool) {
    persist(&pool, |_| {}).await;
    let running = persist(&pool, |_| {}).await;
    set_status(&pool, &running.id, "running").await;
    let done = persist(&pool, |_| {}).await;
    set_status(&pool, &done.id, "done").await;
    let mut app = TestApp::new(pool).await;
    for query in ["queued,running", "queued,%20running"] {
        let (status, _, body) = alice_get(&mut app, &format!("/jobs?state={query}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 2);
    }
}

#[sqlx::test(migrations = false)]
async fn list_invalid_state_returns_400(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) =
        get_as(&mut app, Method::GET, "/jobs?state=invalid", &token).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "Invalid state 'invalid'. Valid values: \
         ['queued', 'running', 'cancelling', 'done', 'failed', 'cancelled']",
    );
}

#[sqlx::test(migrations = false)]
async fn list_malformed_state_filters_return_400(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    for (query, detail) in [
        (
            "state=queued,,done",
            "state must not contain empty entries.",
        ),
        ("state=", "state must not contain empty entries."),
        ("state=queued,queued", "states must not contain duplicates."),
    ] {
        let (status, headers, body) =
            get_as(&mut app, Method::GET, &format!("/jobs?{query}"), &token).await;
        assert_problem(status, &headers, &body, StatusCode::BAD_REQUEST, detail);
    }
}

#[sqlx::test(migrations = false)]
async fn list_filter_by_since(pool: PgPool) {
    let old = persist(&pool, |j| j.name = Some("old".into())).await;
    set_submitted_at(&pool, &old.id, "2026-04-30T00:00:00Z").await;
    let new = persist(&pool, |j| j.name = Some("new".into())).await;
    set_submitted_at(&pool, &new.id, "2026-05-01T01:00:00Z").await;
    let mut app = TestApp::new(pool).await;
    for since in [
        "2026-05-01T00:00:00Z",
        "2026-05-01T09:00:00%2B09:00",
        "2026-05-01T00:00:00",
        "2026-05-01T00:00:00.000000Z",
    ] {
        let (status, _, body) = alice_get(&mut app, &format!("/jobs?since={since}")).await;
        assert_eq!(status, StatusCode::OK, "{since}: {body}");
        assert_eq!(names(&body), ["new"], "{since}");
    }
    let (_, _, body) = alice_get(&mut app, "/jobs?since=2026-05-01T01:00:00Z").await;
    assert_eq!(names(&body), ["new"], "the bound is inclusive");
}

#[sqlx::test(migrations = false)]
async fn list_unparsable_since_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    for since in ["yesterday", "", "2026-13-45T00:00:00Z"] {
        let (status, ..) = alice_get(&mut app, &format!("/jobs?since={since}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{since:?}");
    }
}

#[sqlx::test(migrations = false)]
async fn list_sort_by_priority(pool: PgPool) {
    persist(&pool, |j| {
        j.name = Some("low".into());
        j.priority = 10;
    })
    .await;
    persist(&pool, |j| {
        j.name = Some("high".into());
        j.priority = 90;
    })
    .await;
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs?sort=priority").await;
    assert_eq!(names(&body), ["high", "low"]);
}

#[sqlx::test(migrations = false)]
async fn list_sort_by_user(pool: PgPool) {
    let at = "2026-05-01T00:00:00Z";
    let bob = persist(&pool, |j| {
        j.username = "bob".into();
        j.name = Some("bob-job".into());
    })
    .await;
    set_submitted_at(&pool, &bob.id, at).await;
    let alice = persist(&pool, |j| j.name = Some("alice-job".into())).await;
    set_submitted_at(&pool, &alice.id, at).await;
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (_, _, body) = get_as(
        &mut app,
        Method::GET,
        "/jobs?sort=user&all_users=true",
        &admin,
    )
    .await;
    assert_eq!(names(&body), ["alice-job", "bob-job"]);
}

#[sqlx::test(migrations = false)]
async fn list_sort_by_started_puts_unstarted_last(pool: PgPool) {
    let never = persist(&pool, |j| j.name = Some("never".into())).await;
    let early = persist(&pool, |j| j.name = Some("early".into())).await;
    let late = persist(&pool, |j| j.name = Some("late".into())).await;
    for (job, at) in [
        (&early, "2026-05-01T00:00:00Z"),
        (&late, "2026-05-02T00:00:00Z"),
    ] {
        sqlx::query("UPDATE qjob.jobs SET started_at = $2::timestamptz WHERE id = $1")
            .bind(job.id.as_str())
            .bind(at)
            .execute(&pool)
            .await
            .unwrap();
    }
    let _ = never;
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs?sort=started").await;
    assert_eq!(names(&body), ["late", "early", "never"]);
}

#[sqlx::test(migrations = false)]
async fn list_invalid_sort_returns_400(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = get_as(&mut app, Method::GET, "/jobs?sort=invalid", &token).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "Invalid sort 'invalid'. Valid values: ['submitted', 'started', 'finished', 'priority', 'user']",
    );
}

#[sqlx::test(migrations = false)]
async fn list_total_matches_the_jobs(pool: PgPool) {
    persist(&pool, |_| {}).await;
    persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs").await;
    assert_eq!(body["total"], body["jobs"].as_array().unwrap().len());
}

#[sqlx::test(migrations = false)]
async fn list_limit_restricts_the_jobs_but_not_the_total(pool: PgPool) {
    for name in ["job-a", "job-b", "job-c"] {
        persist(&pool, |j| j.name = Some(name.into())).await;
    }
    let mut app = TestApp::new(pool).await;
    let (_, _, body) = alice_get(&mut app, "/jobs?limit=2").await;
    assert_eq!(body["total"], 3);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(body["limit"], 2);
    assert_eq!(body["offset"], 0);
}

#[sqlx::test(migrations = false)]
async fn list_offset_skips_matching_jobs(pool: PgPool) {
    for name in ["oldest", "middle", "newest"] {
        persist(&pool, |j| j.name = Some(name.into())).await;
    }
    let mut app = TestApp::new(pool).await;
    let (_, _, first) = alice_get(&mut app, "/jobs?limit=1&offset=0").await;
    let (_, _, second) = alice_get(&mut app, "/jobs?limit=1&offset=1").await;
    assert_eq!(names(&first), ["newest"]);
    assert_eq!(names(&second), ["middle"]);
    assert_eq!(second["total"], 3);
    assert_eq!(second["offset"], 1);
}

#[sqlx::test(migrations = false)]
async fn list_out_of_range_paging_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    for query in [
        "limit=0",
        "limit=1001",
        "limit=-1",
        "limit=x",
        "offset=-1",
        "offset=99999999999999999999",
    ] {
        let (status, ..) = alice_get(&mut app, &format!("/jobs?{query}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
    }
    let (status, ..) = alice_get(&mut app, "/jobs?limit=1000").await;
    assert_eq!(status, StatusCode::OK);
}

// TestGetJob

#[sqlx::test(migrations = false)]
async fn get_returns_the_job(pool: PgPool) {
    let job = persist(&pool, |j| {
        j.name = Some("test".into());
        j.req_cpus = 4;
        j.priority = 80;
    })
    .await;
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{}", job.id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], job.id.as_str());
    assert_eq!(body["name"], "test");
    assert_eq!(body["req_cpus"], 4);
    assert_eq!(body["priority"], 80);
}

#[sqlx::test(migrations = false)]
async fn get_unknown_id_returns_404(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{MISSING_ID}"),
        &token,
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Job '000000000000' not found.",
    );
}

#[sqlx::test(migrations = false)]
async fn get_malformed_id_is_an_unknown_job(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    for id in ["00000000-0000-0000-0000-000000000000", "ABCDEF123456", "x"] {
        let token = app.alice.clone();
        let (status, headers, body) =
            get_as(&mut app, Method::GET, &format!("/jobs/{id}"), &token).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::NOT_FOUND,
            &format!("Job '{id}' not found."),
        );
    }
}

#[sqlx::test(migrations = false)]
async fn get_does_not_check_the_owner(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let bob = app.bob.clone();
    let (status, ..) = get_as(&mut app, Method::GET, &format!("/jobs/{}", job.id), &bob).await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn response_has_new_fields(pool: PgPool) {
    let running = persist(&pool, |j| j.walltime_sec = Some(90)).await;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &running.id, &[2, 3], &[1], Timestamp::now(), None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let failed = persist(&pool, |_| {}).await;
    set_status(&pool, &failed.id, "running").await;
    assert!(
        finalize_job(
            &pool,
            &failed.id,
            &Finalization {
                status: JobStatus::Failed,
                fail_reason: Some(FailReason::Oom),
                exit_code: Some(137),
                finished_at: Timestamp::now(),
                peak_mem_mb: Some(777),
            },
        )
        .await
        .unwrap()
    );
    let fresh = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;

    let (_, _, body) = alice_get(&mut app, &format!("/jobs/{}", running.id)).await;
    assert_eq!(body["walltime_sec"], 90);
    assert_eq!(body["assigned_cpus"], json!([2, 3]));
    assert_eq!(body["assigned_gpus"], json!([1]));
    assert_eq!(body["fail_reason"], Value::Null);
    assert!(body["started_at"].is_string());

    let (_, _, body) = alice_get(&mut app, &format!("/jobs/{}", failed.id)).await;
    assert_eq!(body["status"], "failed");
    assert_eq!(body["fail_reason"], "oom");
    assert_eq!(body["peak_mem_mb"], 777);
    assert_eq!(body["exit_code"], 137);

    let (_, _, body) = alice_get(&mut app, &format!("/jobs/{}", fresh.id)).await;
    assert_eq!(body["walltime_sec"], Value::Null);
    assert_eq!(body["assigned_cpus"], json!([]));
    assert_eq!(body["peak_mem_mb"], Value::Null);
}

// Reservations

/// A node of 8 CPUs, GPUs 0–3 and 8192 MB with `max_walltime_sec`, and reservation `lab` of
/// `member` on GPUs 2–3, CPUs 4–7 and 4096 MB, `active` or pending.
async fn reserved_node(
    pool: &PgPool,
    member: &str,
    active: bool,
    max_walltime_sec: Option<u32>,
) -> ReservationRow {
    set_resources(pool, 8, &[0, 1, 2, 3], 8192, max_walltime_sec).await;
    reservation(pool, |r| {
        r.owner = member.into();
        r.members = vec![member.into()];
        r.active = active;
    })
    .await
}

/// The ID, reservation and wait reason of each listed job, in list order.
fn scopes_of(body: &Value) -> Vec<(&str, &Value, &Value)> {
    body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|job| {
            (
                job["id"].as_str().unwrap(),
                &job["reservation"],
                &job["wait_reason"],
            )
        })
        .collect()
}

#[sqlx::test(migrations = false)]
async fn a_members_job_is_checked_against_the_reservation(pool: PgPool) {
    let mut lab = reserved_node(&pool, "alice", true, Some(600)).await;
    let mut app = TestApp::new(pool.clone()).await;
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "#QJOB --gpus 3\n",
            "Requested GPU count 3 is out of bounds (0\u{2013}2) in reservation 'lab'.",
        ),
        (
            "#QJOB --cpus 5\n",
            "Requested CPU count 5 is out of bounds (1\u{2013}4) in reservation 'lab'.",
        ),
        (
            "#QJOB --mem 5G\n",
            "Requested memory 5120 MB is out of bounds (1\u{2013}4096 MB) in reservation 'lab'.",
        ),
        // The walltime limit is the node's.
        (
            "#QJOB --walltime 00:20:00\n",
            "Requested walltime 1200s exceeds the maximum allowed 600s.",
        ),
    ];
    for (text, detail) in cases {
        let (status, headers, body) =
            submit(&mut app, json!({ "script_path": script(&dir, text) })).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    assert_no_event(&mut app);

    let fits = "#QJOB --gpus 2 --cpus 4 --mem 4G\n";
    let (status, _, body) = submit(&mut app, json!({ "script_path": script(&dir, fits) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 2);
    assert_eq!(body["walltime_sec"], 600);
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], Value::Null);

    // A pending reservation bounds its members' jobs all the same.
    lab.active = false;
    lab.gpu_ids = vec![1, 3];
    store_reservation(&pool, &lab).await;
    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 2\n") }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested GPU count 2 exceeds the largest block of consecutive GPU IDs (1) among the \
         managed GPU IDs [1, 3] in reservation 'lab'. Multi-GPU jobs are placed on consecutive \
         GPU IDs only.",
    );
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 1\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], "reservation_pending");
}

#[sqlx::test(migrations = false)]
async fn a_non_member_is_checked_against_the_node(pool: PgPool) {
    // bob's reservation leaves GPUs 0–1 to the shared pool.
    reserved_node(&pool, "bob", true, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 4 --cpus 8 --mem 8G\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["req_gpus"], 4);
    assert_eq!(body["reservation"], Value::Null);
    assert_eq!(body["wait_reason"], "exceeds_shared");

    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 2\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["wait_reason"], Value::Null);

    let (status, headers, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 5\n") }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested GPU count 5 is out of bounds (0\u{2013}4).",
    );
}

#[sqlx::test(migrations = false)]
async fn queued_jobs_report_their_reservation_and_reason(pool: PgPool) {
    let mut lab = reserved_node(&pool, "alice", false, None).await;
    let alices = persist(&pool, |j| j.req_gpus = 1).await;
    let bobs = persist(&pool, |j| j.username = "bob".into()).await;
    let mut app = TestApp::new(pool.clone()).await;

    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{}", alices.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], "reservation_pending");
    let (status, _, body) = alice_get(&mut app, "/jobs?all_users=true&sort=user").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pending = json!("reservation_pending");
    assert_eq!(
        scopes_of(&body),
        [
            (alices.id.as_str(), &json!("lab"), &pending),
            (bobs.id.as_str(), &Value::Null, &Value::Null),
        ]
    );

    // Once active, the job waits only for its turn.
    lab.active = true;
    store_reservation(&pool, &lab).await;
    let (_, _, body) = alice_get(&mut app, &format!("/jobs/{}", alices.id)).await;
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], Value::Null);
}

/// Review Focus 1: the submission was checked against the node, before alice joined `lab`.
#[sqlx::test(migrations = false)]
async fn a_job_queued_before_the_reservation_reports_exceeds_reservation(pool: PgPool) {
    set_resources(&pool, 8, &[0, 1, 2, 3], 8192, None).await;
    let mut app = TestApp::new(pool.clone()).await;
    let dir = TempDir::new().unwrap();
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 4\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reservation"], Value::Null);
    assert_eq!(body["wait_reason"], Value::Null);
    let id = body["id"].as_str().unwrap().to_owned();

    reservation(&pool, |r| {
        r.owner = "alice".into();
        r.members = vec!["alice".into()];
    })
    .await;
    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{id}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "queued");
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], "exceeds_reservation");
    let (_, _, body) = alice_get(&mut app, "/jobs").await;
    let reason = json!("exceeds_reservation");
    assert_eq!(scopes_of(&body), [(id.as_str(), &json!("lab"), &reason)]);
}

/// A reservation past its deadline counts as removed before the scheduler removes it: its former
/// members are in the shared pool, which the node is again.
#[sqlx::test(migrations = false)]
async fn a_member_of_an_expired_reservation_is_in_the_shared_pool(pool: PgPool) {
    let mut lab = reserved_node(&pool, "alice", true, None).await;
    let queued = persist(&pool, |j| j.req_gpus = 1).await;
    lab.expires_at = Some(Timestamp::now() - SignedDuration::from_secs(1));
    store_reservation(&pool, &lab).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();

    // More GPUs than `lab` had, as many as the node has.
    let (status, _, body) = submit(
        &mut app,
        json!({ "script_path": script(&dir, "#QJOB --gpus 4\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reservation"], Value::Null);
    assert_eq!(body["wait_reason"], Value::Null);
    let submitted = body["id"].as_str().unwrap().to_owned();

    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{}", queued.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reservation"], Value::Null);
    assert_eq!(body["wait_reason"], Value::Null);
    let (_, _, body) = alice_get(&mut app, "/jobs?sort=submitted").await;
    assert_eq!(
        scopes_of(&body),
        [
            (submitted.as_str(), &Value::Null, &Value::Null),
            (queued.id.as_str(), &Value::Null, &Value::Null),
        ]
    );
}

#[sqlx::test(migrations = false)]
async fn running_jobs_report_the_reservation_that_started_them(pool: PgPool) {
    let lab = reserved_node(&pool, "alice", true, None).await;
    let inside = persist(&pool, |j| j.name = Some("inside".into())).await;
    let outside = persist(&pool, |j| j.name = Some("outside".into())).await;
    let mut tx = pool.begin().await.unwrap();
    // `outside` started in the shared pool before alice joined `lab`.
    for (job, cpus, gpus, started_by) in [
        (&inside, [4], [2], Some(lab.id)),
        (&outside, [0], [0], None),
    ] {
        assert!(
            mark_running(&mut tx, &job.id, &cpus, &gpus, Timestamp::now(), started_by)
                .await
                .unwrap()
        );
    }
    tx.commit().await.unwrap();
    let mut app = TestApp::new(pool).await;

    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{}", inside.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "running");
    assert_eq!(body["reservation"], "lab");
    assert_eq!(body["wait_reason"], Value::Null);
    let (_, _, body) = alice_get(&mut app, &format!("/jobs/{}", outside.id)).await;
    assert_eq!(body["reservation"], Value::Null);
    assert_eq!(body["wait_reason"], Value::Null);
    let (_, _, body) = alice_get(&mut app, "/jobs?state=running").await;
    let mut listed = scopes_of(&body);
    listed.sort_unstable_by_key(|(id, ..)| *id);
    let mut expected = [
        (inside.id.as_str(), &json!("lab"), &Value::Null),
        (outside.id.as_str(), &Value::Null, &Value::Null),
    ];
    expected.sort_unstable_by_key(|(id, ..)| *id);
    assert_eq!(listed, expected);

    let token = app.alice.clone();
    let (status, _, body) = cancel(&mut app, inside.id.as_str(), &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelling");
    assert_eq!(body["reservation"], "lab");
}

/// The reservation each job reports, as alice reads it.
async fn reservations_of<const N: usize>(app: &mut TestApp, ids: [&JobId; N]) -> [Value; N] {
    let mut found = [const { Value::Null }; N];
    for (id, reservation) in ids.into_iter().zip(&mut found) {
        let (status, _, body) = alice_get(app, &format!("/jobs/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        *reservation = body["reservation"].clone();
    }
    found
}

/// A started job names the reservation that started it while that exists, also once finished;
/// a deleted reservation leaves it none, even when its user is in another one by then.
#[sqlx::test(migrations = false)]
async fn a_jobs_reservation_lasts_as_long_as_the_reservation(pool: PgPool) {
    let lab = reserved_node(&pool, "alice", true, None).await;
    let running = persist(&pool, |j| j.name = Some("running".into())).await;
    let finished = persist(&pool, |j| j.name = Some("finished".into())).await;
    let mut tx = pool.begin().await.unwrap();
    for (job, gpu) in [(&running, 2), (&finished, 3)] {
        assert!(
            mark_running(
                &mut tx,
                &job.id,
                &[gpu + 2],
                &[gpu],
                Timestamp::now(),
                Some(lab.id)
            )
            .await
            .unwrap()
        );
    }
    tx.commit().await.unwrap();
    let done = Finalization {
        status: JobStatus::Done,
        fail_reason: None,
        exit_code: Some(0),
        finished_at: Timestamp::now(),
        peak_mem_mb: None,
    };
    assert!(finalize_job(&pool, &finished.id, &done).await.unwrap());
    let mut app = TestApp::new(pool.clone()).await;
    let jobs = [&running.id, &finished.id];
    assert_eq!(
        reservations_of(&mut app, jobs).await,
        [json!("lab"), json!("lab")]
    );

    let admin = app.admin.clone();
    let (status, _, body) = get_as(&mut app, Method::DELETE, "/reservations/lab", &admin).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    reservation(&pool, |r| {
        r.name = "night".into();
        r.owner = "alice".into();
        r.members = vec!["alice".into()];
        r.gpu_ids = vec![0];
        r.cpu_ids = vec![0, 1];
    })
    .await;
    assert_eq!(
        reservations_of(&mut app, jobs).await,
        [Value::Null, Value::Null]
    );
    let stored = get_job(&pool, &finished.id).await.unwrap().unwrap();
    assert_eq!(stored.reservation_id, None);
}

// TestCancelJob

async fn cancel(app: &mut TestApp, id: &str, token: &str) -> Reply {
    get_as(app, Method::DELETE, &format!("/jobs/{id}"), token).await
}

async fn running(pool: &PgPool, user: &str) -> JobRow {
    let job = persist(pool, |j| j.username = user.into()).await;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &job.id, &[0], &[], Timestamp::now(), None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    job
}

#[sqlx::test(migrations = false)]
async fn cancel_queued_job(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool.clone()).await;
    let token = app.alice.clone();
    let (status, _, body) = cancel(&mut app, job.id.as_str(), &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelled");
    assert!(body["finished_at"].is_string());
    let stored = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Cancelled);
    assert!(stored.finished_at.is_some());
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn cancel_running_notifies_the_engine(pool: PgPool) {
    let job = running(&pool, "alice").await;
    let mut app = TestApp::new(pool.clone()).await;
    let token = app.alice.clone();
    let (status, _, body) = cancel(&mut app, job.id.as_str(), &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelling");
    let stored = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Cancelling);
    assert!(stored.finished_at.is_none());
    match app.events.try_recv() {
        Ok(Event::Cancel(id)) => assert_eq!(id, job.id),
        _ => panic!("expected Event::Cancel"),
    }
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn cancel_cancelling_and_finished_jobs_returns_409(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let token = app.alice.clone();
    for state in ["cancelling", "done", "failed", "cancelled"] {
        let job = persist(&pool, |_| {}).await;
        set_status(&pool, &job.id, state).await;
        let (status, headers, body) = cancel(&mut app, job.id.as_str(), &token).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::CONFLICT,
            &format!("Job '{}' is already in terminal state '{state}'.", job.id),
        );
        assert_eq!(
            get_job(&pool, &job.id)
                .await
                .unwrap()
                .unwrap()
                .status
                .as_str(),
            state
        );
    }
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn cancel_unknown_id_returns_404(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = cancel(&mut app, MISSING_ID, &token).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Job '000000000000' not found.",
    );
    let (status, ..) = cancel(&mut app, "not-an-id", &token).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn cancel_of_another_users_job_returns_403(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool.clone()).await;
    let bob = app.bob.clone();
    let (status, headers, body) = cancel(&mut app, job.id.as_str(), &bob).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        &format!(
            "User 'bob' is not allowed to cancel job '{}' owned by 'alice'.",
            job.id
        ),
    );
    let stored = get_job(&pool, &job.id).await.unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Queued);
    assert_no_event(&mut app);
}

#[sqlx::test(migrations = false)]
async fn admin_can_cancel_any_job(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (status, _, body) = cancel(&mut app, job.id.as_str(), &admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelled");
}

// TestGetLog

/// The OS user running the tests; their jobs' logs pass the owner check.
fn me() -> String {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .expect("the test uid needs a passwd entry for the log tests")
        .name
}

/// `path` fetched with a token of the OS user running the tests.
async fn as_me(app: &mut TestApp, pool: &PgPool, path: &str) -> Reply {
    let token = issue_token(pool, &me()).await;
    get_as(app, Method::GET, path, &token).await
}

async fn with_log(pool: &PgPool, dir: &TempDir, stream: &str, content: &[u8]) -> JobRow {
    let file = dir.path().join(format!("{stream}.log"));
    fs::write(&file, content).unwrap();
    let job = persist(pool, |j| j.username = me()).await;
    set_log(pool, &job.id, stream, &file).await;
    job
}

#[sqlx::test(migrations = false)]
async fn log_without_a_path_says_not_yet_available(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = alice_get(&mut app, &format!("/jobs/{}/log", job.id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["content"],
        format!(
            "Log not yet available for job '{}' (status: queued).",
            job.id
        )
    );
    assert_eq!(body["stream"], "stdout");
    assert_eq!(body["job_id"], job.id.as_str());
}

#[sqlx::test(migrations = false)]
async fn log_returns_stdout_and_stderr(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let job = with_log(&pool, &dir, "stdout", b"hello from job\n").await;
    let stderr = dir.path().join("stderr.log");
    fs::write(&stderr, "error output\n").unwrap();
    set_log(&pool, &job.id, "stderr", &stderr).await;
    let mut app = TestApp::new(pool.clone()).await;
    let token = issue_token(&pool, &me()).await;
    let (status, _, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["content"], "hello from job\n");
    let (_, _, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log?stream=stderr", job.id),
        &token,
    )
    .await;
    assert_eq!(body["content"], "error output\n");
    assert_eq!(body["stream"], "stderr");
}

#[sqlx::test(migrations = false)]
async fn log_is_limited_to_the_tail(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let text = format!("old content\n{}new content\n", "x".repeat(128));
    let job = with_log(&pool, &dir, "stdout", text.as_bytes()).await;
    let mut app = TestApp::new(pool.clone()).await;
    let (_, _, body) = as_me(
        &mut app,
        &pool,
        &format!("/jobs/{}/log?max_bytes=32", job.id),
    )
    .await;
    let content = body["content"].as_str().unwrap();
    assert!(
        content.starts_with(&format!(
            "[log truncated: showing last 32 of {} bytes]\n",
            text.len()
        )),
        "{content}"
    );
    assert!(content.ends_with("new content\n"));
    assert!(!content.contains("old content"));
}

#[sqlx::test(migrations = false)]
async fn log_invalid_stream_returns_400(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log?stream=invalid", job.id),
        &token,
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "stream must be 'stdout' or 'stderr', got 'invalid'.",
    );
}

#[sqlx::test(migrations = false)]
async fn log_out_of_range_max_bytes_returns_422(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    for value in ["0", "16777217", "-1", "x"] {
        let (status, ..) =
            alice_get(&mut app, &format!("/jobs/{}/log?max_bytes={value}", job.id)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    }
    let (status, ..) = alice_get(
        &mut app,
        &format!("/jobs/{}/log?max_bytes=16777216", job.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The range is checked before the job is looked up, as the framework does in Python.
    let (status, ..) = alice_get(&mut app, &format!("/jobs/{MISSING_ID}/log?max_bytes=0")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = false)]
async fn log_unknown_job_returns_404_and_foreign_job_403(pool: PgPool) {
    let job = persist(&pool, |_| {}).await;
    let mut app = TestApp::new(pool).await;
    let (status, headers, body) = alice_get(&mut app, &format!("/jobs/{MISSING_ID}/log")).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Job '000000000000' not found.",
    );
    let bob = app.bob.clone();
    let (status, headers, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &bob,
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Access denied.",
    );
    let admin = app.admin.clone();
    let (status, ..) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn log_not_created_yet_is_a_message(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("later.log");
    let job = persist(&pool, |j| j.username = me()).await;
    set_log(&pool, &job.id, "stdout", &file).await;
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = as_me(&mut app, &pool, &format!("/jobs/{}/log", job.id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["content"],
        format!("Log file not found: {}", file.display())
    );
}

#[sqlx::test(migrations = false)]
async fn log_symlink_is_not_followed(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("secret");
    fs::write(&target, "secret\n").unwrap();
    let link = dir.path().join("stdout.log");
    symlink(&target, &link).unwrap();
    let job = persist(&pool, |j| j.username = me()).await;
    set_log(&pool, &job.id, "stdout", &link).await;
    let mut app = TestApp::new(pool.clone()).await;
    let (status, headers, body) = as_me(&mut app, &pool, &format!("/jobs/{}/log", job.id)).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        &format!("Log file not found: {}", link.display()),
    );
}

#[sqlx::test(migrations = false)]
async fn log_of_another_owner_is_forbidden_over_http(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    // The file belongs to the test user; the job claims to belong to root (uid 0).
    if nix::unistd::getuid().is_root() {
        return;
    }
    let file = dir.path().join("stdout.log");
    fs::write(&file, "x\n").unwrap();
    let job = persist(&pool, |j| j.username = "root".into()).await;
    set_log(&pool, &job.id, "stdout", &file).await;
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (status, ..) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn log_of_the_jobs_own_user_is_readable(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let me = current_user();
    let file = dir.path().join("stdout.log");
    fs::write(&file, "mine\n").unwrap();
    let job = persist(&pool, |j| j.username = me.clone()).await;
    set_log(&pool, &job.id, "stdout", &file).await;
    let mut app = TestApp::new(pool.clone()).await;
    let token = issue_token(&pool, &me).await;
    let (status, _, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["content"], "mine\n");
}

// read_tail

fn my_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

#[test]
fn log_of_other_owner_is_refused() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("log");
    fs::write(&file, "x").unwrap();
    assert!(matches!(
        read_tail(&file, my_uid() + 1, 100),
        Err(LogError::Forbidden(_))
    ));
    assert_eq!(read_tail(&file, my_uid(), 100).unwrap(), "x");
}

#[test]
fn log_with_invalid_utf8() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("log");
    fs::write(&file, b"ok \xff\xfe end").unwrap();
    assert_eq!(
        read_tail(&file, my_uid(), 100).unwrap(),
        "ok \u{fffd}\u{fffd} end"
    );
}

#[test]
fn read_tail_marks_truncation_like_python() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("log");
    fs::write(&file, "0123456789").unwrap();
    assert_eq!(
        read_tail(&file, my_uid(), 4).unwrap(),
        "[log truncated: showing last 4 of 10 bytes]\n6789"
    );
    assert_eq!(read_tail(&file, my_uid(), 10).unwrap(), "0123456789");
    assert_eq!(read_tail(&file, my_uid(), 11).unwrap(), "0123456789");
    fs::write(&file, "").unwrap();
    assert_eq!(read_tail(&file, my_uid(), 4).unwrap(), "");
}

#[test]
fn read_tail_refuses_what_is_not_a_regular_file() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing");
    let err = read_tail(&missing, my_uid(), 10).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!("Log file not found: {}", missing.display())
    );
    assert!(matches!(
        read_tail(dir.path(), my_uid(), 10),
        Err(LogError::NotFound(_))
    ));
    let fifo = dir.path().join("fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let start = Instant::now();
    assert!(matches!(
        read_tail(&fifo, my_uid(), 10),
        Err(LogError::NotFound(_))
    ));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "a FIFO must not block"
    );
    let target = dir.path().join("target");
    fs::write(&target, "x").unwrap();
    let link = dir.path().join("link");
    symlink(&target, &link).unwrap();
    assert!(matches!(
        read_tail(&link, my_uid(), 10),
        Err(LogError::NotFound(_))
    ));
    let dangling = dir.path().join("dangling");
    symlink(dir.path().join("nowhere"), &dangling).unwrap();
    assert!(matches!(
        read_tail(&dangling, my_uid(), 10),
        Err(LogError::NotFound(_))
    ));
}

#[sqlx::test(migrations = false)]
async fn openapi_documents_the_job_routes(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (_, _, doc) = app.call(Method::GET, "/openapi.json", None, None).await;
    let paths = &doc["paths"];
    assert!(paths["/jobs"]["post"].is_object());
    assert!(paths["/jobs"]["get"].is_object());
    assert!(paths["/jobs/{job_id}"]["get"].is_object());
    assert!(paths["/jobs/{job_id}"]["delete"].is_object());
    assert!(paths["/jobs/{job_id}/log"]["get"].is_object());
    let names = |op: &Value| -> Vec<String> {
        op["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                format!(
                    "{}:{}",
                    p["in"].as_str().unwrap(),
                    p["name"].as_str().unwrap()
                )
            })
            .collect()
    };
    assert_eq!(
        names(&paths["/jobs/{job_id}/log"]["get"]),
        ["path:job_id", "query:stream", "query:max_bytes"]
    );
    assert_eq!(names(&paths["/jobs"]["get"]).len(), 7);
    assert_eq!(
        paths["/jobs"]["post"]["responses"]["422"]["content"]["application/problem+json"]["schema"]
            ["$ref"],
        "#/components/schemas/Problem"
    );
    assert!(doc["components"]["schemas"]["JobResponse"].is_object());
}

// Fix round 1

#[sqlx::test(migrations = false)]
async fn list_validates_sort_before_state(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = get_as(
        &mut app,
        Method::GET,
        "/jobs?sort=bogus&state=bogus",
        &token,
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "Invalid sort 'bogus'. Valid values: ['submitted', 'started', 'finished', 'priority', 'user']",
    );
}

#[sqlx::test(migrations = false)]
async fn submit_refuses_scripts_that_are_not_regular_files(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("fifo.sh");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let socket = dir.path().join("socket.sh");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    for path in [
        fifo.to_str().unwrap(),
        socket.to_str().unwrap(),
        "/dev/zero",
    ] {
        let start = Instant::now();
        let (status, headers, body) = tokio::time::timeout(
            Duration::from_secs(10),
            submit(&mut app, json!({ "script_path": path })),
        )
        .await
        .expect("submit must return promptly");
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::NOT_FOUND,
            &format!("Script is not a regular file: {path}"),
        );
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    let path = dir.path().to_str().unwrap();
    let (status, headers, body) = submit(&mut app, json!({ "script_path": path })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        &format!("[Errno 21] Is a directory: '{path}'"),
    );
}

#[sqlx::test(migrations = false)]
async fn submit_reads_only_the_head_of_a_large_script(pool: PgPool) {
    set_resources(&pool, 4, &[], 1024, None).await;
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let mut text = String::from("#!/bin/bash\n#QJOB --name big --cpus 3\n");
    text.push_str(&"echo filler\n".repeat(200_000));
    assert!(text.len() > 2 << 20);
    let (status, _, body) = submit(&mut app, json!({ "script_path": script(&dir, &text) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "big");
    assert_eq!(body["req_cpus"], 3);
}

#[sqlx::test(migrations = false)]
async fn submit_follows_a_symlinked_script(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let dir = TempDir::new().unwrap();
    let real = script(&dir, "#QJOB --name linked\n");
    let link = dir.path().join("link.sh");
    symlink(&real, &link).unwrap();
    let (status, _, body) = submit(&mut app, json!({ "script_path": link })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "linked");
    let resolved = fs::canonicalize(&real).unwrap();
    assert_eq!(body["script_path"], resolved.to_str().unwrap());
}

#[sqlx::test(migrations = false)]
async fn log_of_a_user_without_an_account_is_refused(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    // Readable by everyone, so only the account rule can refuse it.
    let file = dir.path().join("stdout.log");
    fs::write(&file, "readable\n").unwrap();
    let job = persist(&pool, |j| {
        j.username = "qjob-no-such-account-7f3a9c1e5b2d4086".into();
    })
    .await;
    set_log(&pool, &job.id, "stdout", &file).await;
    let mut app = TestApp::new(pool).await;
    let token = app.admin.clone();
    let (status, headers, body) = get_as(
        &mut app,
        Method::GET,
        &format!("/jobs/{}/log", job.id),
        &token,
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Access denied.",
    );
}

#[sqlx::test(migrations = false)]
async fn log_behind_a_symlinked_directory_is_readable(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("stdout.log"), "via link\n").unwrap();
    let linked = dir.path().join("linked");
    symlink(&real, &linked).unwrap();
    let job = persist(&pool, |j| j.username = me()).await;
    set_log(&pool, &job.id, "stdout", &linked.join("stdout.log")).await;
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = as_me(&mut app, &pool, &format!("/jobs/{}/log", job.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["content"], "via link\n");
}

#[sqlx::test(migrations = false)]
async fn log_path_through_a_file_is_a_missing_log(pool: PgPool) {
    let dir = TempDir::new().unwrap();
    let plain = dir.path().join("plain");
    fs::write(&plain, "x").unwrap();
    let path = plain.join("stdout.log");
    let job = persist(&pool, |j| j.username = me()).await;
    set_log(&pool, &job.id, "stdout", &path).await;
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = as_me(&mut app, &pool, &format!("/jobs/{}/log", job.id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["content"],
        format!("Log file not found: {}", path.display())
    );
    assert!(matches!(
        read_tail(&path, my_uid(), 10),
        Err(LogError::NotFound(_))
    ));
}

// A hard link to a file of another user is refused by the owner rule alone (the link has the
// same owner as the target); creating such a file needs root, so no test builds it.
