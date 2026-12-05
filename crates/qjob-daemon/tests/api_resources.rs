//! The resource and token endpoints.

mod common;

use axum::http::header::CACHE_CONTROL;
use axum::http::{Method, StatusCode};
use common::engine_setup::{current_user, reservation};
use common::logs::Logs;
use common::{TestApp, assert_problem, default_host};
use jiff::{SignedDuration, Timestamp};
use qjob_core::job::JobId;
use qjob_core::topology::{NumaNode, Topology};
use qjob_daemon::auth::hash_token;
use qjob_daemon::engine::Event;
use qjob_daemon::state::HostInfo;
use qjob_db::{NewJob, NewReservation, insert_job, mark_running, user_for_token_hash};
use qjob_supervisor::cgroup::Controllers;
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::{Instrument, Level};

type Reply = (StatusCode, axum::http::HeaderMap, Value);

/// A name no host has an account for.
const NO_ACCOUNT: &str = "qjob-no-such-account-7f3a9c1e5b2d4086";

async fn get(app: &mut TestApp, token: &str) -> Reply {
    app.call(Method::GET, "/resources", Some(token), None).await
}

async fn put(app: &mut TestApp, token: &str, body: Value) -> Reply {
    app.call(Method::PUT, "/resources", Some(token), Some(body))
        .await
}

async fn admin_put(app: &mut TestApp, body: Value) -> Reply {
    let token = app.admin.clone();
    put(app, &token, body).await
}

async fn admin_get(app: &mut TestApp) -> Value {
    let token = app.admin.clone();
    let (status, _, body) = get(app, &token).await;
    assert_eq!(status, StatusCode::OK);
    body
}

/// Starts a job of alice that holds the given IDs (the requests match them) in `status`.
async fn hold(pool: &PgPool, status: &str, cpus: &[u32], gpus: &[u32], mem_mb: u32) -> JobId {
    hold_in(pool, None, status, cpus, gpus, mem_mb).await
}

/// [`hold`] for a job that `reservation` started, or the shared pool for `None`.
async fn hold_in(
    pool: &PgPool,
    reservation: Option<i64>,
    status: &str,
    cpus: &[u32],
    gpus: &[u32],
    mem_mb: u32,
) -> JobId {
    qjob_db::migrate(pool).await.unwrap();
    let id = JobId::generate();
    let job = NewJob {
        id: id.clone(),
        username: "alice".into(),
        name: None,
        script_path: "/tmp/job.sh".into(),
        workdir: None,
        req_cpus: u32::try_from(cpus.len()).unwrap(),
        req_gpus: u32::try_from(gpus.len()).unwrap(),
        req_mem_mb: mem_mb,
        walltime_sec: None,
        priority: 50,
        log_stdout: None,
        log_stderr: None,
    };
    insert_job(pool, &job).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, cpus, gpus, Timestamp::now(), reservation)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    if status != "running" {
        set_status(pool, &id, status).await;
    }
    id
}

async fn set_status(pool: &PgPool, id: &JobId, status: &str) {
    sqlx::query("UPDATE qjob.jobs SET status = $2 WHERE id = $1")
        .bind(id.as_str())
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

async fn app_with_gpus(pool: PgPool, gpu_ids: &[u32]) -> TestApp {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = admin_put(&mut app, json!({ "gpu_ids": gpu_ids })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app
}

fn drain_events(app: &mut TestApp) {
    while app.events.try_recv().is_ok() {}
}

fn two_node_host(memory: bool) -> HostInfo {
    let node = |id, cpus: [u32; 2], gpus: [u32; 2]| NumaNode {
        id,
        cores: cpus.iter().map(|&c| vec![c]).collect(),
        gpus: gpus.to_vec(),
        distances: vec![
            (0, if id == 0 { 10 } else { 21 }),
            (1, if id == 1 { 10 } else { 21 }),
        ],
    };
    HostInfo {
        topology: Topology {
            nodes: vec![node(0, [0, 1], [0, 1]), node(1, [2, 3], [2, 3])],
            floating_gpus: Vec::new(),
        },
        controllers: Some(Controllers {
            cpuset: false,
            memory,
        }),
    }
}

// TestGetResources

#[sqlx::test(migrations = false)]
async fn get_returns_200(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, _, _) = get(&mut app, &token).await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn get_requires_a_token(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, headers, body) = app.call(Method::GET, "/resources", None, None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNAUTHORIZED,
        "Invalid or missing token.",
    );
}

#[sqlx::test(migrations = false)]
async fn response_has_every_field(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let body = admin_get(&mut app).await;
    let mut fields: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "enforce_mem",
            "free_gpu_ids",
            "gpu_ids",
            "max_contiguous_free_gpus",
            "max_walltime_sec",
            "mem_enforced",
            "numa_nodes",
            "reservation_max_gpus",
            "reservation_max_sec",
            "reservation_mode",
            "shared",
            "total_cpus",
            "total_gpus",
            "total_mem_mb",
            "used_cpus",
            "used_gpus",
            "used_mem_mb",
        ]
    );
}

#[sqlx::test(migrations = false)]
async fn used_counts_running_jobs(pool: PgPool) {
    hold(&pool, "running", &[0, 1, 2, 3], &[], 512).await;
    let mut app = TestApp::new(pool).await;
    assert_eq!(admin_get(&mut app).await["used_cpus"], 4);
}

#[sqlx::test(migrations = false)]
async fn usage_is_derived_from_active_jobs(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1, 2, 3]).await;
    hold(&pool, "running", &[0, 1], &[1], 1024).await;
    hold(&pool, "cancelling", &[2], &[], 512).await;
    // Jobs that do not hold resources count for nothing.
    hold(&pool, "done", &[3], &[2], 4096).await;
    hold(&pool, "queued", &[3], &[2], 4096).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["used_cpus"], 3);
    assert_eq!(body["used_gpus"], 1);
    assert_eq!(body["used_mem_mb"], 1536);
    assert_eq!(body["free_gpu_ids"], json!([0, 2, 3]));
}

#[sqlx::test(migrations = false)]
async fn free_gpu_ids_exclude_running_and_cancelling_jobs(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1, 2, 3]).await;
    hold(&pool, "running", &[0], &[1], 1).await;
    hold(&pool, "cancelling", &[1], &[3], 1).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["free_gpu_ids"], json!([0, 2]));
    assert_eq!(body["max_contiguous_free_gpus"], 1);
}

#[sqlx::test(migrations = false)]
async fn free_gpu_ids_without_jobs(pool: PgPool) {
    let mut app = app_with_gpus(pool, &[0, 1, 2, 3]).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["free_gpu_ids"], json!([0, 1, 2, 3]));
    assert_eq!(body["max_contiguous_free_gpus"], 4);
}

#[sqlx::test(migrations = false)]
async fn free_gpu_ids_are_ascending(pool: PgPool) {
    let mut app = app_with_gpus(pool, &[10, 9, 2, 1]).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["gpu_ids"], json!([10, 9, 2, 1]));
    assert_eq!(body["free_gpu_ids"], json!([1, 2, 9, 10]));
    assert_eq!(body["max_contiguous_free_gpus"], 2);
}

#[sqlx::test(migrations = false)]
async fn free_gpu_ids_ignore_jobs_that_do_not_hold_gpus(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1, 2, 3]).await;
    for status in ["queued", "done", "failed", "cancelled"] {
        hold(&pool, status, &[0], &[0, 1, 2, 3], 1).await;
    }
    let body = admin_get(&mut app).await;
    assert_eq!(body["free_gpu_ids"], json!([0, 1, 2, 3]));
    assert_eq!(body["max_contiguous_free_gpus"], 4);
}

#[sqlx::test(migrations = false)]
async fn no_free_gpu_ids_when_every_gpu_is_held(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1]).await;
    hold(&pool, "running", &[0], &[0, 1], 1).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["free_gpu_ids"], json!([]));
    assert_eq!(body["max_contiguous_free_gpus"], 0);
}

#[sqlx::test(migrations = false)]
async fn enforce_mem_defaults_to_true_but_reports_not_enforced(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["enforce_mem"], true);
    assert_eq!(body["mem_enforced"], false);
}

#[sqlx::test(migrations = false)]
async fn enforcement_with_controller(pool: PgPool) {
    let host = HostInfo {
        topology: default_host().topology,
        controllers: Some(Controllers {
            cpuset: false,
            memory: true,
        }),
    };
    let mut app = TestApp::with_host(pool, host).await;
    let body = admin_get(&mut app).await;
    assert_eq!(
        (body["enforce_mem"].clone(), body["mem_enforced"].clone()),
        (json!(true), json!(true))
    );

    let (status, _, body) = admin_put(&mut app, json!({ "enforce_mem": false })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (body["enforce_mem"].clone(), body["mem_enforced"].clone()),
        (json!(false), json!(false))
    );

    let (status, _, body) = admin_put(&mut app, json!({ "enforce_mem": true })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (body["enforce_mem"].clone(), body["mem_enforced"].clone()),
        (json!(true), json!(true))
    );
}

#[sqlx::test(migrations = false)]
async fn numa_nodes_are_reported(pool: PgPool) {
    let mut app = TestApp::with_host(pool.clone(), two_node_host(true)).await;
    let (status, _, _) = admin_put(
        &mut app,
        json!({ "total_cpus": 4, "gpu_ids": [0, 1, 2, 3] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    hold(&pool, "running", &[0, 2], &[1, 2], 1).await;
    let body = admin_get(&mut app).await;
    assert_eq!(
        body["numa_nodes"],
        json!([
            { "id": 0, "cpus": [0, 1], "gpus": [0, 1], "free_cpus": 1, "free_gpus": [0] },
            { "id": 1, "cpus": [2, 3], "gpus": [2, 3], "free_cpus": 1, "free_gpus": [3] },
        ])
    );
}

// TestUpdateResources

#[sqlx::test(migrations = false)]
async fn put_returns_200(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = admin_put(&mut app, json!({ "total_cpus": 16 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total_cpus"], 16);
}

#[sqlx::test(migrations = false)]
async fn put_by_non_admin_returns_403(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();
    let (status, headers, body) = put(&mut app, &token, json!({ "total_cpus": 16 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Admin privileges required.",
    );
    assert_ne!(admin_get(&mut app).await["total_cpus"], 16);
}

#[sqlx::test(migrations = false)]
async fn put_updates_cpus(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    admin_put(&mut app, json!({ "total_cpus": 32 })).await;
    assert_eq!(admin_get(&mut app).await["total_cpus"], 32);
}

#[sqlx::test(migrations = false)]
async fn put_values_the_database_cannot_hold_returns_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let cases = [
        (
            json!({ "total_mem_mb": 2_147_483_648_u32 }),
            "total_mem_mb must be at most 2147483647.",
        ),
        (
            json!({ "max_walltime_sec": 4_294_967_295_u32 }),
            "max_walltime_sec must be at most 2147483647.",
        ),
        (
            json!({ "gpu_ids": [2_147_483_648_u32] }),
            "gpu_ids must be at most 2147483647.",
        ),
        (
            json!({ "total_cpus": 2_147_483_648_u32 }),
            "total_cpus must be at most 8192.",
        ),
        (
            json!({ "total_gpus": 4_294_967_295_u32 }),
            "total_gpus must be at most 1024.",
        ),
        (
            json!({ "gpu_ids": (0..1025).collect::<Vec<u32>>() }),
            "gpu_ids must name at most 1024 GPUs.",
        ),
    ];
    for (body, detail) in cases {
        let (status, headers, body) = admin_put(&mut app, body).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    let (status, _, body) = admin_put(&mut app, json!({ "total_gpus": 1024 })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_gpus"], 1024);
}

#[sqlx::test(migrations = false)]
async fn put_cpus_the_host_does_not_show_warns_and_is_kept(pool: PgPool) {
    let logs = Logs::default();
    let mut app = TestApp::new(pool).await;

    let (status, _, body) = admin_put(&mut app, json!({ "total_cpus": 18 }))
        .instrument(logs.span())
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_cpus"], 18);
    assert_eq!(
        logs.at(Level::WARN),
        [
            "the managed CPUs 16-17 are on no NUMA node the host shows; they count as on the first \
          node"
        ]
    );
    admin_put(&mut app, json!({ "total_mem_mb": 512 }))
        .instrument(logs.span())
        .await;
    assert_eq!(logs.at(Level::WARN).len(), 1);
}

#[sqlx::test(migrations = false)]
async fn put_total_gpus_alone_numbers_the_gpus_from_zero(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    admin_put(&mut app, json!({ "total_gpus": 4 })).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["total_gpus"], 4);
    assert_eq!(body["gpu_ids"], json!([0, 1, 2, 3]));
}

#[sqlx::test(migrations = false)]
async fn put_updates_gpu_ids(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = admin_put(&mut app, json!({ "gpu_ids": [1, 3, 7] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total_gpus"], 3);
    assert_eq!(body["gpu_ids"], json!([1, 3, 7]));
}

#[sqlx::test(migrations = false)]
async fn put_with_matching_total_gpus_and_gpu_ids_keeps_the_ids(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) =
        admin_put(&mut app, json!({ "total_gpus": 2, "gpu_ids": [5, 4] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["gpu_ids"], json!([5, 4]));
}

#[sqlx::test(migrations = false)]
async fn put_gpu_ids_reports_free_gpu_ids(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = admin_put(&mut app, json!({ "gpu_ids": [0, 1, 3] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["free_gpu_ids"], json!([0, 1, 3]));
    assert_eq!(body["max_contiguous_free_gpus"], 2);
}

#[sqlx::test(migrations = false)]
async fn put_without_gpu_ids_reports_free_ids_of_stored_configuration(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1, 2, 3]).await;
    hold(&pool, "running", &[0], &[1], 1).await;
    let (status, _, body) = admin_put(&mut app, json!({ "total_cpus": 8 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["free_gpu_ids"], json!([0, 2, 3]));
    assert_eq!(body["max_contiguous_free_gpus"], 2);
}

#[sqlx::test(migrations = false)]
async fn put_updates_mem_and_walltime(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    admin_put(
        &mut app,
        json!({ "total_mem_mb": 65536, "max_walltime_sec": 3600 }),
    )
    .await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["total_mem_mb"], 65536);
    assert_eq!(body["max_walltime_sec"], 3600);
}

#[sqlx::test(migrations = false)]
async fn put_rejects_invalid_bodies_with_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let cases = [
        (
            json!({}),
            "At least one of total_cpus, total_gpus, gpu_ids, total_mem_mb, max_walltime_sec, \
             enforce_mem, reservation_mode, reservation_max_gpus, reservation_max_sec must be set.",
        ),
        (
            json!({ "total_cpus": 0 }),
            "total_cpus must be greater than 0.",
        ),
        (
            json!({ "total_mem_mb": 0 }),
            "total_mem_mb must be greater than 0.",
        ),
        (
            json!({ "max_walltime_sec": 0 }),
            "max_walltime_sec must be greater than 0.",
        ),
        (
            json!({ "gpu_ids": [1, 1] }),
            "gpu_ids must not contain duplicates.",
        ),
        (
            json!({ "total_gpus": 3, "gpu_ids": [0, 1] }),
            "total_gpus must match the number of gpu_ids when both are set.",
        ),
    ];
    for (body, detail) in cases {
        let (status, headers, reply) = admin_put(&mut app, body.clone()).await;
        assert_problem(
            status,
            &headers,
            &reply,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    // Typed out of range: the extractor words these, so only the status is fixed.
    for body in [
        json!({ "total_gpus": -1 }),
        json!({ "gpu_ids": [-1] }),
        json!({ "total_cpus": "many" }),
    ] {
        let (status, ..) = admin_put(&mut app, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert!(
        app.events.try_recv().is_err(),
        "a refused update wakes nobody"
    );
}

#[sqlx::test(migrations = false)]
async fn put_partial_update_preserves_other_fields(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    admin_put(&mut app, json!({ "total_cpus": 8, "total_gpus": 2 })).await;
    admin_put(&mut app, json!({ "total_cpus": 16 })).await;
    let body = admin_get(&mut app).await;
    assert_eq!(body["total_cpus"], 16);
    assert_eq!(body["total_gpus"], 2);
}

#[sqlx::test(migrations = false)]
async fn put_may_reduce_below_what_jobs_hold(pool: PgPool) {
    let mut app = app_with_gpus(pool.clone(), &[0, 1, 2, 3]).await;
    hold(&pool, "running", &[0, 1, 2], &[2, 3], 1024).await;
    let (status, _, body) =
        admin_put(&mut app, json!({ "total_cpus": 1, "gpu_ids": [0, 1] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["used_cpus"], 3);
    assert_eq!(body["free_gpu_ids"], json!([0, 1]));
}

#[sqlx::test(migrations = false)]
async fn enabling_enforcement_without_memory_controller_is_rejected(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = admin_put(&mut app, json!({ "enforce_mem": false })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enforce_mem"], false);

    let (status, headers, body) = admin_put(&mut app, json!({ "enforce_mem": true })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "Memory limits cannot be enforced: the memory cgroup controller is not available.",
    );
    assert_eq!(admin_get(&mut app).await["enforce_mem"], false);
}

#[sqlx::test(migrations = false)]
async fn a_refused_enforcement_changes_nothing_else(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    admin_put(&mut app, json!({ "enforce_mem": false })).await;
    let (status, ..) = admin_put(&mut app, json!({ "enforce_mem": true, "total_cpus": 3 })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_ne!(admin_get(&mut app).await["total_cpus"], 3);
}

#[sqlx::test(migrations = false)]
async fn keeping_enforcement_on_without_controller_is_accepted(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) =
        admin_put(&mut app, json!({ "enforce_mem": true, "total_cpus": 3 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (body["enforce_mem"].clone(), body["mem_enforced"].clone()),
        (json!(true), json!(false))
    );
}

#[sqlx::test(migrations = false)]
async fn update_wakes_the_engine(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    drain_events(&mut app);
    let (status, ..) = admin_put(&mut app, json!({ "total_cpus": 2 })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));
}

// Reservations

/// Inserts the pending reservation `night` of bob on GPU 1, CPUs 8–9 and 2048 MB, `edit`ed.
async fn night(pool: &PgPool, edit: impl FnOnce(&mut NewReservation)) {
    reservation(pool, |r| {
        r.name = "night".into();
        r.owner = "bob".into();
        r.members = vec!["bob".into()];
        r.gpu_ids = vec![1];
        r.cpu_ids = vec![8, 9];
        r.mem_mb = 2048;
        r.active = false;
        edit(r);
    })
    .await;
}

fn settings(body: &Value) -> (Value, Value, Value) {
    (
        body["reservation_mode"].clone(),
        body["reservation_max_gpus"].clone(),
        body["reservation_max_sec"].clone(),
    )
}

#[sqlx::test(migrations = false)]
async fn the_shared_pool_excludes_reserved_ids_and_memory(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "total_cpus": 16, "gpu_ids": [0, 1, 2, 3, 4, 5], "total_mem_mb": 16384 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `lab` holds GPUs 2–3, CPUs 4–7 and 4096 MB; the pending `night` GPU 5, CPUs 8–9, 2048 MB.
    let lab = reservation(&pool, |_| {}).await;
    night(&pool, |r| r.gpu_ids = vec![5]).await;
    hold(&pool, "running", &[0, 1], &[0], 1024).await;
    // Started in the shared pool before `lab` became active, on its IDs.
    hold(&pool, "cancelling", &[5], &[3], 256).await;
    hold_in(&pool, Some(lab.id), "running", &[4], &[2], 512).await;

    let body = admin_get(&mut app).await;
    // The fields of before still describe the whole node.
    assert_eq!(body["total_cpus"], 16);
    assert_eq!(body["gpu_ids"], json!([0, 1, 2, 3, 4, 5]));
    assert_eq!(body["total_mem_mb"], 16384);
    assert_eq!(
        (
            body["used_cpus"].clone(),
            body["used_gpus"].clone(),
            body["used_mem_mb"].clone()
        ),
        (json!(4), json!(3), json!(1792))
    );
    assert_eq!(body["free_gpu_ids"], json!([1, 4, 5]));
    assert_eq!(body["max_contiguous_free_gpus"], 2);
    // The shared pool: what no reservation holds, pending ones included. Its IDs count whoever
    // holds them; its memory counts the jobs it started.
    assert_eq!(
        body["shared"],
        json!({
            "cpus": 10,
            "gpu_ids": [0, 1, 4],
            "mem_mb": 10240,
            "used_cpus": 2,
            "used_gpus": 1,
            "used_mem_mb": 1280,
            "free_gpu_ids": [1, 4],
            "max_contiguous_free_gpus": 1,
        })
    );
}

/// Review Focus 2: a reservation may take every GPU, CPU and megabyte.
#[sqlx::test(migrations = false)]
async fn a_fully_reserved_node_reports_an_empty_shared_pool(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "total_cpus": 4, "gpu_ids": [0, 1], "total_mem_mb": 4096 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    reservation(&pool, |r| {
        r.gpu_ids = vec![0, 1];
        r.cpu_ids = vec![0, 1, 2, 3];
        r.mem_mb = 4096;
    })
    .await;
    let token = app.alice.clone();
    let (status, _, body) = get(&mut app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["shared"],
        json!({
            "cpus": 0,
            "gpu_ids": [],
            "mem_mb": 0,
            "used_cpus": 0,
            "used_gpus": 0,
            "used_mem_mb": 0,
            "free_gpu_ids": [],
            "max_contiguous_free_gpus": 0,
        })
    );
    assert_eq!(body["free_gpu_ids"], json!([0, 1]));
    assert_eq!(body["total_cpus"], 4);
}

/// A reservation past its deadline counts as removed before the scheduler removes it, as the
/// list of reservations shows it.
#[sqlx::test(migrations = false)]
async fn an_expired_reservation_leaves_the_whole_node_shared(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "total_cpus": 8, "gpu_ids": [0, 1, 2, 3], "total_mem_mb": 8192 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    reservation(&pool, |r| {
        r.expires_at = Some(Timestamp::now() - SignedDuration::from_secs(1));
    })
    .await;
    let token = app.alice.clone();
    let (status, _, body) = get(&mut app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["shared"],
        json!({
            "cpus": 8,
            "gpu_ids": [0, 1, 2, 3],
            "mem_mb": 8192,
            "used_cpus": 0,
            "used_gpus": 0,
            "used_mem_mb": 0,
            "free_gpu_ids": [0, 1, 2, 3],
            "max_contiguous_free_gpus": 4,
        })
    );
    let (status, _, body) = app
        .call(Method::GET, "/reservations", Some(&token), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reservations"], json!([]));
}

#[sqlx::test(migrations = false)]
async fn admins_set_the_mode_and_the_limits(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    assert_eq!(
        settings(&admin_get(&mut app).await),
        (json!("admin"), Value::Null, Value::Null)
    );

    let (status, _, body) = admin_put(&mut app, json!({ "reservation_mode": "self" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(settings(&body), (json!("self"), Value::Null, Value::Null));
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "reservation_max_gpus": 2, "reservation_max_sec": 86400 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(settings(&body), (json!("self"), json!(2), json!(86400)));
    assert_eq!(
        settings(&admin_get(&mut app).await),
        (json!("self"), json!(2), json!(86400))
    );

    // 0 removes a limit.
    let (status, _, body) = admin_put(&mut app, json!({ "reservation_max_gpus": 0 })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(settings(&body), (json!("self"), Value::Null, json!(86400)));
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "reservation_max_sec": 0, "reservation_mode": "admin" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        settings(&admin_get(&mut app).await),
        (json!("admin"), Value::Null, Value::Null)
    );

    let token = app.alice.clone();
    let (status, headers, body) =
        put(&mut app, &token, json!({ "reservation_mode": "self" })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Admin privileges required.",
    );
    assert_eq!(admin_get(&mut app).await["reservation_mode"], "admin");
}

/// Asserts that each body is refused with 409 and its detail, and that nothing woke the engine.
async fn assert_conflicts(app: &mut TestApp, cases: &[(Value, &str)]) {
    drain_events(app);
    for (body, detail) in cases {
        let (status, headers, reply) = admin_put(app, body.clone()).await;
        assert_problem(status, &headers, &reply, StatusCode::CONFLICT, detail);
    }
    assert!(
        app.events.try_recv().is_err(),
        "a refused update wakes nobody"
    );
}

#[sqlx::test(migrations = false)]
async fn removing_a_reserved_gpu_is_a_conflict(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "total_cpus": 16, "gpu_ids": [0, 1, 2, 3], "total_mem_mb": 8192 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    reservation(&pool, |_| {}).await;
    night(&pool, |_| {}).await;
    assert_conflicts(
        &mut app,
        &[
            (
                json!({ "gpu_ids": [0, 1, 2] }),
                "The change would stop managing reserved IDs: GPU IDs [3] of reservation 'lab'. \
                 Change or release those reservations first.",
            ),
            (
                json!({ "total_gpus": 1 }),
                "The change would stop managing reserved IDs: GPU IDs [2, 3] of reservation \
                 'lab', GPU IDs [1] of reservation 'night'. Change or release those reservations \
                 first.",
            ),
        ],
    )
    .await;
    assert_eq!(admin_get(&mut app).await["gpu_ids"], json!([0, 1, 2, 3]));

    // A GPU no reservation holds may go.
    let (status, _, body) = admin_put(&mut app, json!({ "gpu_ids": [3, 2, 1, 7] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gpu_ids"], json!([3, 2, 1, 7]));
}

#[sqlx::test(migrations = false)]
async fn shrinking_cpus_or_memory_under_the_reservations_is_a_conflict(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let (status, _, body) = admin_put(
        &mut app,
        json!({ "total_cpus": 16, "gpu_ids": [0, 1, 2, 3], "total_mem_mb": 8192 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    reservation(&pool, |_| {}).await;
    night(&pool, |_| {}).await;
    assert_conflicts(
        &mut app,
        &[
            (
                json!({ "total_cpus": 9 }),
                "The change would stop managing reserved IDs: CPU IDs [9] of reservation 'night'. \
                 Change or release those reservations first.",
            ),
            (
                json!({ "total_cpus": 6, "gpu_ids": [0, 1] }),
                "The change would stop managing reserved IDs: GPU IDs [2, 3] and CPU IDs [6, 7] of \
                 reservation 'lab', CPU IDs [8, 9] of reservation 'night'. Change or release those \
                 reservations first.",
            ),
            (
                json!({ "total_mem_mb": 6143 }),
                "The reservations hold 6144 MB in all, more than total_mem_mb 6143: reservation \
                 'lab' 4096 MB, reservation 'night' 2048 MB. Set total_mem_mb to at least 6144, or \
                 shrink or release reservations first.",
            ),
        ],
    )
    .await;
    let body = admin_get(&mut app).await;
    assert_eq!(
        (body["total_cpus"].clone(), body["total_mem_mb"].clone()),
        (json!(16), json!(8192))
    );

    // Down to what the reservations hold is fine.
    let (status, _, body) =
        admin_put(&mut app, json!({ "total_cpus": 10, "total_mem_mb": 6144 })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["total_cpus"].clone(), body["total_mem_mb"].clone()),
        (json!(10), json!(6144))
    );
    assert_eq!(body["shared"]["mem_mb"], 0);
}

// POST /auth/token

async fn issue(app: &mut TestApp, token: Option<&str>, username: &str) -> Reply {
    app.call(
        Method::POST,
        "/auth/token",
        token,
        Some(json!({ "username": username })),
    )
    .await
}

#[sqlx::test(migrations = false)]
async fn admin_issues_a_token_for_an_os_user(pool: PgPool) {
    let mut app = TestApp::new(pool.clone()).await;
    let me = current_user();
    let admin = app.admin.clone();
    let (status, headers, body) = issue(&mut app, Some(&admin), &me).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(headers[CACHE_CONTROL], "no-store");
    assert_eq!(body["username"], me.as_str());
    let token = body["token"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert_eq!(
        user_for_token_hash(&pool, &hash_token(token))
            .await
            .unwrap()
            .as_deref(),
        Some(me.as_str())
    );
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT token_hash FROM qjob.tokens WHERE username = $1")
            .bind(&me)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(stored, [hash_token(token)]);

    let (status, ..) = get(&mut app, token).await;
    assert_eq!(status, StatusCode::OK, "the new token authenticates");
}

#[sqlx::test(migrations = false)]
async fn token_for_a_user_without_an_account_is_400(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (status, headers, body) = issue(&mut app, Some(&admin), NO_ACCOUNT).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        &format!("OS user '{NO_ACCOUNT}' does not exist."),
    );
}

#[sqlx::test(migrations = false)]
async fn a_second_token_for_the_same_user_is_409(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let me = current_user();
    let admin = app.admin.clone();
    let (status, ..) = issue(&mut app, Some(&admin), &me).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, headers, body) = issue(&mut app, Some(&admin), &me).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!("User '{me}' already has a token. Revoke it first."),
    );
}

/// The CLI asks who it is instead of trusting `$USER`.
#[sqlx::test(migrations = false)]
async fn whoami_names_the_owner_of_the_token(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let tokens = [
        (app.alice.clone(), "alice", false),
        (app.admin.clone(), "boss", true),
    ];
    for (token, username, admin) in tokens {
        let (status, _, body) = app
            .call(Method::GET, "/auth/whoami", Some(&token), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({ "username": username, "admin": admin }));
    }
    let (status, headers, body) = app.call(Method::GET, "/auth/whoami", None, None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNAUTHORIZED,
        "Invalid or missing token.",
    );
}

#[sqlx::test(migrations = false)]
async fn only_admins_issue_tokens(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let alice = app.alice.clone();
    let (status, headers, body) = issue(&mut app, Some(&alice), &current_user()).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Admin privileges required.",
    );
    let (status, ..) = issue(&mut app, None, &current_user()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = false)]
async fn token_request_without_a_username_is_422(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (status, ..) = app
        .call(Method::POST, "/auth/token", Some(&admin), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

// OpenAPI

#[sqlx::test(migrations = false)]
async fn openapi_lists_all_paths(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = app.call(Method::GET, "/openapi.json", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let paths = body["paths"].as_object().unwrap();
    for path in [
        "/auth/token",
        "/jobs",
        "/jobs/{job_id}",
        "/jobs/{job_id}/log",
        "/resources",
        "/reservations",
        "/reservations/{name}",
        "/health",
    ] {
        assert!(paths.contains_key(path), "{path} is missing");
    }
    assert!(paths["/resources"]["get"].is_object() && paths["/resources"]["put"].is_object());
    for (path, method) in [
        ("/reservations", "get"),
        ("/reservations", "post"),
        ("/reservations/{name}", "get"),
        ("/reservations/{name}", "patch"),
        ("/reservations/{name}", "delete"),
    ] {
        assert!(
            paths[path][method].is_object(),
            "{method} {path} is missing"
        );
    }
}
