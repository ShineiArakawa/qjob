//! The reservation endpoints (design §6.3–§6.9, §9).

mod common;

use std::ops::Range;

use axum::http::{HeaderMap, Method, StatusCode};
use common::{TestApp, assert_problem, expect_problem, issue_token, parse_json, request, send};
use jiff::{SignedDuration, Timestamp};
use qjob_core::job::{JobId, JobStatus};
use qjob_core::reservation::ReservationMode;
use qjob_core::topology::Topology;
use qjob_daemon::engine::Event;
use qjob_daemon::state::HostInfo;
use qjob_db::{
    JobRow, NewJob, ResourceRow, get_job, insert_job, list_reservations, lock_resources,
    mark_running, update_resources,
};
use serde_json::{Value, json};
use sqlx::PgPool;

type Reply = (StatusCode, HeaderMap, Value);

/// A name no host has an account for.
const NO_ACCOUNT: &str = "qjob-no-such-account-7f3a9c1e5b2d4086";

// Helpers

/// A user with an OS account and a token; not an administrator.
#[derive(Debug)]
struct User {
    name: String,
    token: String,
}

/// The app on one node with CPUs 0–31, GPUs 0–3 and 64000 MB in `admin` mode, and three users.
///
/// Each GPU's partition is 8 CPUs (GPU `i` has `8i..8i + 8`) and its share of memory 16000 MB.
struct Lab {
    app: TestApp,
    users: [User; 3],
}

async fn lab(pool: PgPool) -> Lab {
    let host = HostInfo {
        topology: Topology::flat(32, &[0, 1, 2, 3]),
        controllers: None,
    };
    let app = TestApp::with_host(pool, host).await;
    configure(&app.pool, |resources| {
        resources.total_cpus = 32;
        resources.gpu_ids = vec![0, 1, 2, 3];
        resources.total_mem_mb = 64_000;
    })
    .await;
    let mut users = Vec::new();
    for name in accounts() {
        let token = issue_token(&app.pool, &name).await;
        users.push(User { name, token });
    }
    Lab {
        app,
        users: users.try_into().unwrap(),
    }
}

/// Three accounts of the usual system users that this host has; the test app's administrator
/// is "boss", so none of them is one.
fn accounts() -> Vec<String> {
    let found: Vec<String> = ["daemon", "bin", "sys", "nobody", "games", "man"]
        .into_iter()
        .filter(|name| matches!(nix::unistd::User::from_name(name), Ok(Some(_))))
        .map(str::to_owned)
        .take(3)
        .collect();
    assert_eq!(found.len(), 3, "the host lacks the usual system accounts");
    found
}

/// Changes the stored resource settings.
async fn configure(pool: &PgPool, edit: impl FnOnce(&mut ResourceRow)) {
    let mut tx = pool.begin().await.unwrap();
    let mut resources = lock_resources(&mut tx).await.unwrap();
    edit(&mut resources);
    update_resources(&mut tx, &resources).await.unwrap();
    tx.commit().await.unwrap();
}

/// Switches to `self` mode with the given limits.
async fn self_mode(pool: &PgPool, max_gpus: Option<u32>, max_sec: Option<u32>) {
    configure(pool, |resources| {
        resources.reservation_mode = ReservationMode::SelfService;
        resources.reservation_max_gpus = max_gpus;
        resources.reservation_max_sec = max_sec;
    })
    .await;
}

/// Starts a job of `user` holding `cpus` and `gpus` (its request matches them), as started by
/// the reservation `started_by`; `edit` adjusts it before it is queued.
async fn start_job(
    pool: &PgPool,
    user: &str,
    cpus: &[u32],
    gpus: &[u32],
    started_by: Option<i64>,
    edit: impl FnOnce(&mut NewJob),
) -> JobRow {
    let mut job = NewJob {
        id: JobId::generate(),
        username: user.to_owned(),
        name: None,
        script_path: "/tmp/job.sh".into(),
        workdir: None,
        req_cpus: u32::try_from(cpus.len()).unwrap(),
        req_gpus: u32::try_from(gpus.len()).unwrap(),
        req_mem_mb: 1000,
        walltime_sec: None,
        priority: 50,
        log_stdout: None,
        log_stderr: None,
    };
    edit(&mut job);
    insert_job(pool, &job).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &job.id, cpus, gpus, Timestamp::now(), started_by)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    get_job(pool, &job.id).await.unwrap().unwrap()
}

/// No reservation names.
const NONE: [&str; 0] = [];

/// The names of the stored reservations.
async fn stored(pool: &PgPool) -> Vec<String> {
    list_reservations(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect()
}

/// The stored ID of reservation `name`.
async fn reservation_id(pool: &PgPool, name: &str) -> i64 {
    list_reservations(pool)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.name == name)
        .unwrap()
        .id
}

async fn create(app: &mut TestApp, token: &str, body: Value) -> Reply {
    app.call(Method::POST, "/reservations", Some(token), Some(body))
        .await
}

/// Creates a reservation and returns it, asserting 201.
async fn created(app: &mut TestApp, token: &str, body: Value) -> Value {
    let (status, _, reply) = create(app, token, body).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply
}

async fn change(app: &mut TestApp, token: &str, name: &str, body: Value) -> Reply {
    let path = format!("/reservations/{name}");
    app.call(Method::PATCH, &path, Some(token), Some(body))
        .await
}

/// Changes a reservation and returns it, asserting 200.
async fn changed(app: &mut TestApp, token: &str, name: &str, body: Value) -> Value {
    let (status, _, reply) = change(app, token, name, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

async fn release(app: &mut TestApp, token: &str, name: &str) -> Reply {
    let path = format!("/reservations/{name}");
    app.call(Method::DELETE, &path, Some(token), None).await
}

async fn show(app: &mut TestApp, token: &str, name: &str) -> Reply {
    let path = format!("/reservations/{name}");
    app.call(Method::GET, &path, Some(token), None).await
}

/// Now plus `seconds`, to the second.
fn from_now(seconds: i64) -> Timestamp {
    Timestamp::from_second(Timestamp::now().as_second() + seconds).unwrap()
}

/// A timestamp of a response.
fn at(value: &Value) -> Timestamp {
    value
        .as_str()
        .unwrap_or_else(|| panic!("not a timestamp: {value}"))
        .parse()
        .unwrap()
}

fn ids(range: Range<u32>) -> Value {
    json!(range.collect::<Vec<u32>>())
}

/// The users as `members` lists them: ascending.
fn members(users: &[&User]) -> Value {
    let mut names: Vec<&str> = users.iter().map(|user| user.name.as_str()).collect();
    names.sort_unstable();
    json!(names)
}

fn drain_events(app: &mut TestApp) {
    while app.events.try_recv().is_ok() {}
}

// Creation

#[sqlx::test(migrations = false)]
async fn admin_creates_an_active_reservation_with_defaults(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpu_ids": [3, 2], "forever": true }),
    )
    .await;
    assert_eq!(body["name"], owner.name.as_str(), "named after its owner");
    assert_eq!(body["owner"], owner.name.as_str());
    assert_eq!(body["members"], members(&[&owner]), "the owner is a member");
    assert_eq!(body["gpu_ids"], json!([2, 3]));
    assert_eq!(body["cpu_ids"], ids(16..32));
    assert_eq!(body["mem_mb"], 32_000);
    assert_eq!(body["status"], "active");
    assert!(at(&body["activated_at"]) <= Timestamp::now());
    assert_eq!(
        (
            &body["expires_at"],
            &body["duration_sec"],
            &body["ready_by"]
        ),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    assert_eq!(
        (&body["used_gpus"], &body["used_cpus"], &body["used_mem_mb"]),
        (&json!(0), &json!(0), &json!(0))
    );
    assert_eq!(body["free_gpu_ids"], json!([2, 3]));
    assert_eq!(body["blockers"], json!([]));
    assert_eq!(body["mem_shortfall_mb"], 0);

    let rows = list_reservations(&app.pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].active);
    assert_eq!(rows[0].members, [owner.name.as_str()]);
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));
}

#[sqlx::test(migrations = false)]
async fn count_only_picks_a_free_block(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    start_job(&app.pool, &other.name, &[0, 1], &[0], None, |_| {}).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpus": 2, "until": from_now(3600) }),
    )
    .await;
    // GPUs 1–2 are free too, but 2–3 sit at the end of the unreserved run 0–3.
    assert_eq!(body["gpu_ids"], json!([2, 3]));
    assert_eq!(body["cpu_ids"], ids(16..32));
    assert_eq!(body["status"], "active");
}

/// `choose_block` sees no members: their jobs are left out, so they do not push the block away.
#[sqlx::test(migrations = false)]
async fn a_members_own_job_does_not_push_the_block_away(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, _],
    } = lab(pool).await;
    start_job(&app.pool, &member.name, &[0, 1], &[0], None, |_| {}).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "members": [member.name], "gpus": 2, "forever": true }),
    )
    .await;
    assert_eq!(body["gpu_ids"], json!([0, 1]));
    assert_eq!(body["status"], "active", "a member's job does not block");
    assert_eq!(body["members"], members(&[&owner, &member]));
    assert_eq!(
        (&body["used_gpus"], &body["used_cpus"], &body["used_mem_mb"]),
        (&json!(1), &json!(2), &json!(0)),
        "the job holds IDs but counts its memory in the shared pool"
    );
    assert_eq!(body["free_gpu_ids"], json!([1]));
}

#[sqlx::test(migrations = false)]
async fn a_busy_gpu_makes_it_pending_with_the_reason(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let job = start_job(&app.pool, &other.name, &[16, 17], &[2], None, |job| {
        job.walltime_sec = Some(3600);
    })
    .await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpu_ids": [2, 3], "for_sec": 7200 }),
    )
    .await;
    assert_eq!(body["status"], "pending");
    assert_eq!(body["activated_at"], Value::Null);
    assert_eq!(
        body["expires_at"],
        Value::Null,
        "--for counts from activation"
    );
    assert_eq!(body["duration_sec"], 7200);
    let ends = job.started_at.unwrap() + SignedDuration::from_secs(3600);
    let blockers = body["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 1, "{body}");
    assert_eq!(blockers[0]["job_id"], job.id.as_str());
    assert_eq!(blockers[0]["user"], other.name.as_str());
    assert_eq!(blockers[0]["gpus"], json!([2]));
    assert_eq!(blockers[0]["cpus"], json!([16, 17]));
    assert_eq!(at(&blockers[0]["ends_by"]), ends);
    assert_eq!(at(&body["ready_by"]), ends);
    assert_eq!(body["mem_shortfall_mb"], 0);
    assert_eq!(
        (
            &body["used_gpus"],
            &body["used_cpus"],
            &body["free_gpu_ids"]
        ),
        (&json!(1), &json!(2), &json!([3]))
    );
}

#[sqlx::test(migrations = false)]
async fn a_blocker_without_walltime_gives_no_ready_time(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let job = start_job(&app.pool, &other.name, &[24], &[3], None, |_| {}).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpu_ids": [2, 3], "forever": true }),
    )
    .await;
    assert_eq!(body["status"], "pending");
    assert_eq!(body["ready_by"], Value::Null);
    assert_eq!(body["blockers"][0]["job_id"], job.id.as_str());
    assert_eq!(body["blockers"][0]["gpus"], json!([3]));
    assert_eq!(body["blockers"][0]["cpus"], json!([24]));
    assert_eq!(body["blockers"][0]["ends_by"], Value::Null);
}

#[sqlx::test(migrations = false)]
async fn overlapping_gpus_are_a_conflict(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let until = from_now(3600);
    created(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": owner.name, "gpu_ids": [2, 3], "until": until }),
    )
    .await;

    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": other.name, "gpu_ids": [1, 3], "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!(
            "GPU IDs [3] are held by reservation 'night' (owner '{}', until {until}).",
            owner.name
        ),
    );

    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": other.name, "gpus": 3, "forever": true }),
    )
    .await;
    let detail = expect_problem(status, &headers, &body, StatusCode::CONFLICT).detail;
    assert!(
        detail.starts_with(
            "No 3 consecutive GPUs with enough CPUs are left outside the reservations"
        ) && detail.contains("'night'")
            && detail.contains(&owner.name),
        "{detail}"
    );
    assert_eq!(list_reservations(&app.pool).await.unwrap().len(), 1);
}

#[sqlx::test(migrations = false)]
async fn a_member_of_another_reservation_is_a_conflict(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": owner.name, "members": [member.name],
                "gpu_ids": [0], "forever": true }),
    )
    .await;

    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": other.name, "members": [member.name], "gpu_ids": [1], "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!(
            "User '{}' is already a member of reservation 'night' (owner '{}', without end).",
            member.name, owner.name
        ),
    );
    // The owner is a member too.
    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "name": "day", "owner": owner.name, "gpu_ids": [1], "forever": true }),
    )
    .await;
    let detail = expect_problem(status, &headers, &body, StatusCode::CONFLICT).detail;
    assert!(
        detail.contains(&format!("User '{}'", owner.name)),
        "{detail}"
    );
    assert_eq!(list_reservations(&app.pool).await.unwrap().len(), 1);
}

#[sqlx::test(migrations = false)]
async fn a_taken_name_is_a_conflict(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let night = created(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": owner.name, "gpu_ids": [0], "for_sec": 60 }),
    )
    .await;
    // Active at once, so its deadline is fixed; the detail shows it to the second.
    let until = at(&night["expires_at"]).strftime("%Y-%m-%dT%H:%M:%SZ");
    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": other.name, "gpu_ids": [1], "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!(
            "A reservation named 'night' already exists (owner '{}', until {until}).",
            owner.name
        ),
    );
    assert_eq!(stored(&app.pool).await, ["night"]);
}

/// The same status as `POST /auth/token` gives for a user without an account.
#[sqlx::test(migrations = false)]
async fn an_unknown_os_user_is_refused(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let (token_status, ..) = app
        .call(
            Method::POST,
            "/auth/token",
            Some(&admin),
            Some(json!({ "username": NO_ACCOUNT })),
        )
        .await;
    assert_eq!(token_status, StatusCode::BAD_REQUEST);

    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "members": [NO_ACCOUNT], "gpu_ids": [0], "forever": true }),
    )
    .await;
    assert_eq!(status, token_status);
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        &format!("OS user '{NO_ACCOUNT}' does not exist."),
    );
    // Without `owner`, the caller owns it: the administrator "boss" has no account here.
    let (status, headers, body) =
        create(&mut app, &admin, json!({ "gpu_ids": [0], "forever": true })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "OS user 'boss' does not exist.",
    );
    assert_eq!(stored(&app.pool).await, NONE);
}

#[sqlx::test(migrations = false)]
async fn a_past_deadline_is_refused(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let until = from_now(-60);
    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpu_ids": [0], "until": until }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        &format!("The end {until} is not in the future."),
    );
    assert_eq!(stored(&app.pool).await, NONE);
}

#[sqlx::test(migrations = false)]
async fn memory_beyond_the_node_is_refused(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "gpu_ids": [0, 1], "mem_mb": 48_000, "forever": true }),
    )
    .await;

    // The default, 32000 MB for two of four GPUs, is refused as well.
    for (asked, mem) in [(json!(null), 32_000), (json!(16_001), 16_001)] {
        let (status, headers, body) = create(
            &mut app,
            &admin,
            json!({ "owner": other.name, "gpu_ids": [2, 3], "mem_mb": asked, "forever": true }),
        )
        .await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!(
                "Requested memory {mem} MB exceeds what the other reservations leave of the \
                 node's 64000 MB: at most 16000 MB."
            ),
        );
    }
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": other.name, "gpu_ids": [2, 3], "mem_mb": 16_000, "forever": true }),
    )
    .await;
    assert_eq!(body["mem_mb"], 16_000);
}

#[sqlx::test(migrations = false)]
async fn names_that_cannot_be_a_path_segment_are_refused(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let long = "n".repeat(65);
    let cases = [
        ("", "Reservation name must not be empty.".to_owned()),
        (
            "a/b",
            "Reservation name 'a/b' cannot be a URL path segment: it must not contain '/' \
             or be '.' or '..'."
                .to_owned(),
        ),
        (
            "..",
            "Reservation name '..' cannot be a URL path segment: it must not contain '/' \
             or be '.' or '..'."
                .to_owned(),
        ),
        (
            "a\u{1b}[31m",
            "Reservation name 'a\\x1b[31m' contains a control character.".to_owned(),
        ),
        (
            long.as_str(),
            format!("Reservation name '{long}' is longer than 64 characters."),
        ),
    ];
    for (name, detail) in cases {
        let (status, headers, body) = create(
            &mut app,
            &admin,
            json!({ "name": name, "owner": owner.name, "gpu_ids": [0], "forever": true }),
        )
        .await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            &detail,
        );
    }
    let (status, headers, body) = create(
        &mut app,
        &admin,
        json!({ "owner": owner.name, "members": [""], "gpu_ids": [0], "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Member must not be empty.",
    );
    let body = created(
        &mut app,
        &admin,
        json!({ "name": "n".repeat(64), "owner": owner.name, "gpu_ids": [0], "forever": true }),
    )
    .await;
    assert_eq!(body["name"], "n".repeat(64));
}

// Permissions

#[sqlx::test(migrations = false)]
async fn users_cannot_create_in_admin_mode(pool: PgPool) {
    let Lab {
        mut app,
        users: [user, ..],
    } = lab(pool).await;
    let (status, headers, body) = create(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [0], "for_sec": 3600 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may create reservations: the reservation mode is 'admin'.",
    );
    assert_eq!(stored(&app.pool).await, NONE);
}

#[sqlx::test(migrations = false)]
async fn users_create_their_own_in_self_mode(pool: PgPool) {
    let Lab {
        mut app,
        users: [user, member, other],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    let before = Timestamp::now();
    let body = created(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [1], "for_sec": 3600, "members": [member.name] }),
    )
    .await;
    assert_eq!(body["owner"], user.name.as_str());
    assert_eq!(body["name"], user.name.as_str());
    assert_eq!(body["members"], members(&[&user, &member]));
    assert_eq!(body["status"], "active");
    assert_eq!(body["duration_sec"], Value::Null);
    let expires = at(&body["expires_at"]);
    let hour = SignedDuration::from_secs(3600);
    assert!(before + hour <= expires && expires <= Timestamp::now() + hour);

    // Naming oneself as the owner is no different.
    let body = created(
        &mut app,
        &other.token,
        json!({ "owner": other.name, "gpu_ids": [2], "for_sec": 60 }),
    )
    .await;
    assert_eq!(body["owner"], other.name.as_str());
}

#[sqlx::test(migrations = false)]
async fn users_cannot_name_another_owner_or_forever(pool: PgPool) {
    let Lab {
        mut app,
        users: [user, _, other],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    let (status, headers, body) = create(
        &mut app,
        &user.token,
        json!({ "owner": other.name, "gpu_ids": [0], "for_sec": 60 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may create a reservation for another user.",
    );
    let (status, headers, body) = create(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [0], "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may make a reservation without end.",
    );
    assert_eq!(stored(&app.pool).await, NONE);
}

/// The accounts are looked up outside the resource row lock, but only for a caller who may make
/// the request: anyone else learns nothing of them.
#[sqlx::test(migrations = false)]
async fn a_caller_without_the_right_is_refused_before_accounts_are_looked_up(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [0], "forever": true }),
    )
    .await;
    let stranger = json!([NO_ACCOUNT]);

    let (status, headers, body) = create(
        &mut app,
        &other.token,
        json!({ "members": stranger, "gpu_ids": [1], "for_sec": 60 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may create reservations: the reservation mode is 'admin'.",
    );
    let (status, headers, body) = change(
        &mut app,
        &other.token,
        "lab",
        json!({ "add_members": stranger }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may change reservations: the reservation mode is 'admin'.",
    );

    self_mode(&app.pool, None, None).await;
    let (status, headers, body) = create(
        &mut app,
        &other.token,
        json!({ "owner": owner.name, "members": stranger, "gpu_ids": [1], "for_sec": 60 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may create a reservation for another user.",
    );
    let (status, headers, body) = change(
        &mut app,
        &other.token,
        "lab",
        json!({ "add_members": stranger }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        &format!(
            "Only the owner '{}' or an administrator may change reservation 'lab'.",
            owner.name
        ),
    );
    assert_eq!(stored(&app.pool).await, ["lab"]);
}

#[sqlx::test(migrations = false)]
async fn self_mode_limits_bind_users_but_not_admins(pool: PgPool) {
    let Lab {
        mut app,
        users: [user, ..],
    } = lab(pool).await;
    self_mode(&app.pool, Some(1), Some(3600)).await;

    let (status, headers, body) =
        create(&mut app, &user.token, json!({ "gpus": 2, "for_sec": 600 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested GPU count 2 exceeds the limit of 1 per reservation.",
    );
    let (status, headers, body) = create(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [0], "for_sec": 7200 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested duration 7200 s exceeds the limit of 3600 s per reservation.",
    );
    let until = from_now(7200);
    let (status, headers, body) = create(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [0], "until": until }),
    )
    .await;
    let detail = expect_problem(status, &headers, &body, StatusCode::UNPROCESSABLE_ENTITY).detail;
    assert!(
        detail.starts_with(&format!(
            "The end {until} is beyond the limit of 3600 s per reservation: it must be at or \
             before "
        )),
        "{detail}"
    );
    assert_eq!(stored(&app.pool).await, NONE);

    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "owner": user.name, "gpus": 2, "for_sec": 7200 }),
    )
    .await;
    assert_eq!(body["gpu_ids"].as_array().unwrap().len(), 2);
}

#[sqlx::test(migrations = false)]
async fn users_cannot_take_more_cpus_or_memory_than_the_share(pool: PgPool) {
    let Lab {
        mut app,
        users: [user, ..],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    let refusals = [
        (
            json!({ "gpu_ids": [1], "cpus": 9, "for_sec": 60 }),
            "Requested CPU count 9 exceeds 8, the share of GPU IDs [1]; only administrators \
             may ask for more.",
        ),
        (
            json!({ "gpu_ids": [1], "mem_mb": 16_001, "for_sec": 60 }),
            "Requested memory 16001 MB exceeds 16000 MB, the share of GPU IDs [1]; only \
             administrators may ask for more.",
        ),
    ];
    for (request, detail) in refusals {
        let (status, headers, body) = create(&mut app, &user.token, request).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    let body = created(
        &mut app,
        &user.token,
        json!({ "gpu_ids": [1], "cpus": 4, "mem_mb": 8000, "for_sec": 60 }),
    )
    .await;
    assert_eq!(body["cpu_ids"], ids(8..12));
    assert_eq!(body["mem_mb"], 8000);

    // The same bound holds for a change, also for amounts kept while the GPUs shrink.
    let (status, headers, body) =
        change(&mut app, &user.token, &user.name, json!({ "cpus": 9 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested CPU count 9 exceeds 8, the share of GPU IDs [1]; only administrators \
         may ask for more.",
    );
    let body = changed(
        &mut app,
        &user.token,
        &user.name,
        json!({ "gpu_ids": [1, 2] }),
    )
    .await;
    assert_eq!(
        (body["cpu_ids"].clone(), body["mem_mb"].clone()),
        (ids(8..24), json!(32_000))
    );
    let (status, headers, body) = change(
        &mut app,
        &user.token,
        &user.name,
        json!({ "gpu_ids": [1], "cpus": 8, "mem_mb": 32_000 }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested memory 32000 MB exceeds 16000 MB, the share of GPU IDs [1]; only \
         administrators may ask for more.",
    );
}

#[sqlx::test(migrations = false)]
async fn everyone_can_list_and_read(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    self_mode(&app.pool, Some(2), Some(86_400)).await;
    let admin = app.admin.clone();
    let made = created(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": owner.name, "gpu_ids": [2, 3], "forever": true }),
    )
    .await;

    let alice = app.alice.clone();
    for token in [alice, other.token.clone(), admin] {
        let (status, _, body) = app
            .call(Method::GET, "/reservations", Some(&token), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["mode"], "self");
        assert_eq!(body["max_gpus"], 2);
        assert_eq!(body["max_sec"], 86_400);
        assert_eq!(body["reservations"], json!([made]));

        let (status, _, body) = show(&mut app, &token, "night").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, made);
    }

    let (status, headers, body) = show(&mut app, &other.token, "nope").await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Reservation 'nope' not found.",
    );
    let (status, ..) = app.call(Method::GET, "/reservations", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = false)]
async fn an_empty_list_shows_the_default_mode(pool: PgPool) {
    let Lab { mut app, .. } = lab(pool).await;
    let alice = app.alice.clone();
    let (status, _, body) = app
        .call(Method::GET, "/reservations", Some(&alice), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "reservations": [], "mode": "admin", "max_gpus": null, "max_sec": null })
    );
}

// Changes and release

#[sqlx::test(migrations = false)]
async fn the_owner_extends_the_deadline(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    created(
        &mut app,
        &owner.token,
        json!({ "gpu_ids": [1], "until": from_now(3600) }),
    )
    .await;
    let later = from_now(7200);
    let body = changed(
        &mut app,
        &owner.token,
        &owner.name,
        json!({ "until": later }),
    )
    .await;
    assert_eq!(at(&body["expires_at"]), later);
    assert_eq!(body["status"], "active");
    let (_, _, shown) = show(&mut app, &owner.token, &owner.name).await;
    assert_eq!(at(&shown["expires_at"]), later);
}

#[sqlx::test(migrations = false)]
async fn for_on_an_active_reservation_counts_from_now(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [1], "forever": true }),
    )
    .await;
    let before = Timestamp::now();
    let body = changed(&mut app, &admin, "lab", json!({ "for_sec": 3600 })).await;
    let after = Timestamp::now();
    let expires = at(&body["expires_at"]);
    let hour = SignedDuration::from_secs(3600);
    assert!(
        before + hour <= expires && expires <= after + hour,
        "{expires} is not an hour after the request"
    );
    assert_eq!(body["duration_sec"], Value::Null);
    assert_eq!(body["status"], "active");
    let (_, _, shown) = show(&mut app, &admin, "lab").await;
    assert_eq!(shown, body, "the response is what was stored");
}

#[sqlx::test(migrations = false)]
async fn for_on_a_pending_reservation_counts_from_activation(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    start_job(&app.pool, &other.name, &[8], &[1], None, |_| {}).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [1], "for_sec": 60 }),
    )
    .await;
    assert_eq!(body["status"], "pending");
    let body = changed(&mut app, &admin, "lab", json!({ "for_sec": 600 })).await;
    assert_eq!(body["duration_sec"], 600);
    assert_eq!(body["expires_at"], Value::Null);
    assert_eq!(body["status"], "pending");
}

#[sqlx::test(migrations = false)]
async fn growing_onto_a_busy_gpu_returns_to_pending(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, _, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let until = from_now(86_400);
    let body = created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [2], "until": until }),
    )
    .await;
    assert_eq!(body["status"], "active");
    let job = start_job(&app.pool, &other.name, &[24], &[3], None, |job| {
        job.walltime_sec = Some(600);
    })
    .await;

    let body = changed(&mut app, &admin, "lab", json!({ "gpu_ids": [2, 3] })).await;
    assert_eq!(body["status"], "pending");
    assert_eq!(body["activated_at"], Value::Null);
    assert_eq!(at(&body["expires_at"]), until, "the deadline does not move");
    assert_eq!(body["gpu_ids"], json!([2, 3]));
    assert_eq!(body["cpu_ids"], ids(16..32));
    assert_eq!(body["blockers"][0]["job_id"], job.id.as_str());
    assert_eq!(body["blockers"][0]["gpus"], json!([3]));
    assert_eq!(body["blockers"][0]["cpus"], json!([24]));
    let (_, _, shown) = show(&mut app, &admin, "lab").await;
    assert_eq!(shown["status"], "pending");
    assert!(!list_reservations(&app.pool).await.unwrap()[0].active);
}

#[sqlx::test(migrations = false)]
async fn changing_gpus_resets_cpus_and_memory_to_the_defaults(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    let body = created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [0, 1], "cpus": 8,
                "forever": true }),
    )
    .await;
    assert_eq!(body["cpu_ids"], ids(0..8));
    assert_eq!(body["mem_mb"], 32_000);

    // Without new GPUs, what is not named stays.
    let body = changed(&mut app, &admin, "lab", json!({ "mem_mb": 1000 })).await;
    assert_eq!(body["cpu_ids"], ids(0..8));
    assert_eq!(body["mem_mb"], 1000);

    let body = changed(&mut app, &admin, "lab", json!({ "gpu_ids": [0, 1, 2] })).await;
    assert_eq!(body["cpu_ids"], ids(0..24));
    assert_eq!(body["mem_mb"], 48_000);

    let body = changed(
        &mut app,
        &admin,
        "lab",
        json!({ "gpu_ids": [2, 3], "cpus": 4, "mem_mb": 2000 }),
    )
    .await;
    assert_eq!(body["gpu_ids"], json!([2, 3]));
    assert_eq!(body["cpu_ids"], ids(16..20));
    assert_eq!(body["mem_mb"], 2000);
}

#[sqlx::test(migrations = false)]
async fn memory_cannot_shrink_below_what_its_jobs_hold(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, _],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "members": [member.name],
                "gpu_ids": [2, 3], "forever": true }),
    )
    .await;
    let id = reservation_id(&app.pool, "lab").await;
    start_job(&app.pool, &member.name, &[16, 17], &[2], Some(id), |job| {
        job.req_mem_mb = 20_000;
    })
    .await;

    let (status, headers, body) =
        change(&mut app, &admin, "lab", json!({ "mem_mb": 19_999 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        "Reservation 'lab' cannot hold less memory than its running jobs use: 20000 MB.",
    );
    let body = changed(&mut app, &admin, "lab", json!({ "mem_mb": 20_000 })).await;
    assert_eq!(
        (&body["mem_mb"], &body["used_mem_mb"]),
        (&json!(20_000), &json!(20_000))
    );
}

#[sqlx::test(migrations = false)]
async fn a_member_leaves_in_self_mode_but_the_owner_cannot(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, _],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    created(
        &mut app,
        &owner.token,
        json!({ "members": [member.name], "gpu_ids": [1], "for_sec": 3600 }),
    )
    .await;

    let leave = json!({ "remove_members": [member.name] });
    let body = changed(&mut app, &member.token, &owner.name, leave).await;
    assert_eq!(body["members"], members(&[&owner]));
    assert_eq!(
        list_reservations(&app.pool).await.unwrap()[0].members,
        [owner.name.as_str()]
    );

    let leave = json!({ "remove_members": [owner.name] });
    let (status, headers, body) = change(&mut app, &owner.token, &owner.name, leave).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!(
            "The owner '{}' cannot be removed from reservation '{}'.",
            owner.name, owner.name
        ),
    );

    // In `admin` mode, leaving is for administrators to do.
    let admin = app.admin.clone();
    changed(
        &mut app,
        &admin,
        &owner.name,
        json!({ "add_members": [member.name] }),
    )
    .await;
    configure(&app.pool, |resources| {
        resources.reservation_mode = ReservationMode::Admin;
    })
    .await;
    let leave = json!({ "remove_members": [member.name] });
    let (status, headers, body) = change(&mut app, &member.token, &owner.name, leave).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may change reservations: the reservation mode is 'admin'.",
    );
}

#[sqlx::test(migrations = false)]
async fn only_the_owner_or_an_admin_changes_and_releases(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, other],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    created(
        &mut app,
        &owner.token,
        json!({ "members": [member.name], "gpu_ids": [1], "for_sec": 3600 }),
    )
    .await;
    let name = owner.name.clone();

    for user in [&member, &other] {
        let (status, headers, body) =
            change(&mut app, &user.token, &name, json!({ "mem_mb": 1000 })).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::FORBIDDEN,
            &format!(
                "Only the owner '{name}' or an administrator may change reservation '{name}'."
            ),
        );
        let (status, headers, body) = release(&mut app, &user.token, &name).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::FORBIDDEN,
            &format!(
                "Only the owner '{name}' or an administrator may release reservation '{name}'."
            ),
        );
    }
    // Someone else cannot leave for a member either.
    let (status, ..) = change(
        &mut app,
        &other.token,
        &name,
        json!({ "remove_members": [member.name] }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let body = changed(&mut app, &owner.token, &name, json!({ "mem_mb": 1000 })).await;
    assert_eq!(body["mem_mb"], 1000);
    let admin = app.admin.clone();
    let body = changed(&mut app, &admin, &name, json!({ "mem_mb": 2000 })).await;
    assert_eq!(body["mem_mb"], 2000);

    // In `admin` mode the owner loses both.
    configure(&app.pool, |resources| {
        resources.reservation_mode = ReservationMode::Admin;
    })
    .await;
    let (status, headers, body) =
        change(&mut app, &owner.token, &name, json!({ "mem_mb": 3000 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may change reservations: the reservation mode is 'admin'.",
    );
    let (status, headers, body) = release(&mut app, &owner.token, &name).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may release reservations: the reservation mode is 'admin'.",
    );
    let (status, ..) = release(&mut app, &admin, &name).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = false)]
async fn release_keeps_running_jobs_and_wakes_the_engine(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, _],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "members": [member.name],
                "gpu_ids": [2, 3], "forever": true }),
    )
    .await;
    let id = reservation_id(&app.pool, "lab").await;
    let job = start_job(&app.pool, &member.name, &[16, 17], &[2], Some(id), |_| {}).await;
    drain_events(&mut app);

    let (status, _, body) = release(&mut app, &admin, "lab").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));

    let after = get_job(&app.pool, &job.id).await.unwrap().unwrap();
    assert_eq!(after.status, JobStatus::Running);
    assert_eq!(after.reservation_id, None);
    assert_eq!(after.assigned_gpus, [2]);
    assert_eq!(stored(&app.pool).await, NONE);
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM qjob.reservation_members")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(members, 0);

    let (status, headers, body) = release(&mut app, &admin, "lab").await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "Reservation 'lab' not found.",
    );
}

/// Creates the reservation of `owner` in `self` mode, as `owner`, on GPU 1 for ten minutes.
async fn own_reservation(app: &mut TestApp, owner: &User) -> Value {
    created(app, &owner.token, json!({ "gpu_ids": [1], "for_sec": 600 })).await
}

#[sqlx::test(migrations = false)]
async fn users_cannot_change_a_reservation_to_one_without_end(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    self_mode(&app.pool, None, None).await;
    let before = own_reservation(&mut app, &owner).await;

    let (status, headers, body) = change(
        &mut app,
        &owner.token,
        &owner.name,
        json!({ "forever": true }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may make a reservation without end.",
    );
    let (_, _, shown) = show(&mut app, &owner.token, &owner.name).await;
    assert_eq!(shown, before);

    let admin = app.admin.clone();
    let body = changed(&mut app, &admin, &owner.name, json!({ "forever": true })).await;
    assert_eq!(
        (&body["expires_at"], &body["duration_sec"]),
        (&Value::Null, &Value::Null)
    );
}

#[sqlx::test(migrations = false)]
async fn self_mode_limits_bind_changes_of_users_but_not_admins(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    self_mode(&app.pool, Some(1), Some(3600)).await;
    let before = own_reservation(&mut app, &owner).await;

    let refusals = [
        (
            json!({ "gpu_ids": [1, 2] }),
            "Requested GPU count 2 exceeds the limit of 1 per reservation.",
        ),
        (
            json!({ "for_sec": 7200 }),
            "Requested duration 7200 s exceeds the limit of 3600 s per reservation.",
        ),
    ];
    for (request, detail) in refusals {
        let (status, headers, body) = change(&mut app, &owner.token, &owner.name, request).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNPROCESSABLE_ENTITY,
            detail,
        );
    }
    let until = from_now(7200);
    let asked = Timestamp::now();
    let (status, headers, body) = change(
        &mut app,
        &owner.token,
        &owner.name,
        json!({ "until": until }),
    )
    .await;
    let answered = Timestamp::now();
    let detail = expect_problem(status, &headers, &body, StatusCode::UNPROCESSABLE_ENTITY).detail;
    let latest = detail
        .strip_prefix(&format!(
            "The end {until} is beyond the limit of 3600 s per reservation: it must be at or \
             before "
        ))
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or_else(|| panic!("{detail}"));
    let latest: Timestamp = latest.parse().unwrap();
    // An hour after the request, to the second.
    let hour = SignedDuration::from_secs(3600);
    assert!(
        asked + hour - SignedDuration::from_secs(1) <= latest && latest <= answered + hour,
        "{detail}"
    );
    let (_, _, shown) = show(&mut app, &owner.token, &owner.name).await;
    assert_eq!(shown, before, "a refused change changes nothing");

    let admin = app.admin.clone();
    let body = changed(
        &mut app,
        &admin,
        &owner.name,
        json!({ "gpu_ids": [1, 2], "until": until }),
    )
    .await;
    assert_eq!(body["gpu_ids"], json!([1, 2]));
    assert_eq!(at(&body["expires_at"]), until);
}

#[sqlx::test(migrations = false)]
async fn adding_a_member_of_another_reservation_is_a_conflict(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, member, other],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "night", "owner": owner.name, "members": [member.name],
                "gpu_ids": [0], "forever": true }),
    )
    .await;
    created(
        &mut app,
        &admin,
        json!({ "name": "day", "owner": other.name, "gpu_ids": [1], "forever": true }),
    )
    .await;

    let (status, headers, body) = change(
        &mut app,
        &admin,
        "day",
        json!({ "add_members": [member.name] }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::CONFLICT,
        &format!(
            "User '{}' is already a member of reservation 'night' (owner '{}', without end).",
            member.name, owner.name
        ),
    );
    let (_, _, shown) = show(&mut app, &admin, "day").await;
    assert_eq!(shown["members"], members(&[&other]));
}

/// The same status as `POST /auth/token` gives for a user without an account.
#[sqlx::test(migrations = false)]
async fn adding_a_user_without_an_os_account_is_refused(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [0], "forever": true }),
    )
    .await;

    let (status, headers, body) = change(
        &mut app,
        &admin,
        "lab",
        json!({ "add_members": [NO_ACCOUNT] }),
    )
    .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        &format!("OS user '{NO_ACCOUNT}' does not exist."),
    );
    let (_, _, shown) = show(&mut app, &admin, "lab").await;
    assert_eq!(shown["members"], members(&[&owner]));
}

#[sqlx::test(migrations = false)]
async fn a_change_wakes_the_engine_but_a_refusal_does_not(pool: PgPool) {
    let Lab {
        mut app,
        users: [owner, ..],
    } = lab(pool).await;
    let admin = app.admin.clone();
    created(
        &mut app,
        &admin,
        json!({ "name": "lab", "owner": owner.name, "gpu_ids": [0], "forever": true }),
    )
    .await;
    drain_events(&mut app);

    let (status, headers, body) =
        change(&mut app, &admin, "lab", json!({ "mem_mb": 64_001 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Requested memory 64001 MB exceeds what the other reservations leave of the node's \
         64000 MB: at most 64000 MB.",
    );
    let (status, headers, body) =
        change(&mut app, &owner.token, "lab", json!({ "mem_mb": 1000 })).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Only administrators may change reservations: the reservation mode is 'admin'.",
    );
    assert!(app.events.try_recv().is_err(), "a refusal wakes nobody");

    changed(&mut app, &admin, "lab", json!({ "mem_mb": 1000 })).await;
    assert!(matches!(app.events.try_recv(), Ok(Event::Wake)));
    assert!(app.events.try_recv().is_err());
}

/// Review Focus 3: the resource row lock serializes two creations of the same GPUs.
#[sqlx::test(migrations = false)]
async fn concurrent_overlapping_creates_yield_one_winner(pool: PgPool) {
    let Lab {
        app,
        users: [first, second, _],
    } = lab(pool).await;
    let body = |owner: &User| json!({ "name": owner.name, "owner": owner.name, "gpu_ids": [2, 3], "forever": true });
    let post = |owner: &User| {
        request(
            Method::POST,
            "/reservations",
            Some(&app.admin),
            Some(body(owner)),
        )
    };
    let (mut one, mut two) = (app.router.clone(), app.router.clone());
    let (a, b) = tokio::join!(send(&mut one, post(&first)), send(&mut two, post(&second)));

    let mut statuses = [a.0, b.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    let (won, lost) = if a.0 == StatusCode::CREATED {
        (parse_json(&a.2), parse_json(&b.2))
    } else {
        (parse_json(&b.2), parse_json(&a.2))
    };
    let winner = won["name"].as_str().unwrap();
    let detail = lost["detail"].as_str().unwrap();
    assert!(
        detail.contains(&format!("reservation '{winner}'")),
        "{detail}"
    );
    let rows = list_reservations(&app.pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, winner);
}
