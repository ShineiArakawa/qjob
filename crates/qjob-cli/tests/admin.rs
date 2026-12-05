//! Runs the administrator commands of the `qjob` binary.
//!
//! Every run starts from an empty environment and names its database (always one created for
//! the test), API address, token file, home directory and env file.

mod common;

use std::io::Write;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nix::unistd::{Uid, User};
use qjob_daemon::auth::hash_token;
use qjob_db::SchedulerLock;
use sqlx::PgPool;
use tempfile::TempDir;

use common::{db_password, fresh_db};

/// Home directory, token path and env file for one run of the binary.
struct Sandbox {
    dir: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The command with an empty environment; `db_url` and `api_url` are always given.
    fn command(&self, db_url: &str, api_url: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
        command
            .env_clear()
            .env("HOME", self.dir.path())
            .env("QJOB_DB_URL", db_url)
            .env("QJOB_API_URL", api_url)
            .env("QJOB_TOKEN_PATH", self.path("token"))
            .current_dir(self.dir.path())
            .arg("--env-file")
            .arg(self.path("no-such-env-file"))
            .args(args)
            .stdin(Stdio::null());
        command
    }

    fn run(&self, db_url: &str, args: &[&str]) -> Output {
        self.command(db_url, &closed_url(), args).output().unwrap()
    }

    /// Runs with `input` on standard input.
    fn run_with_input(&self, db_url: &str, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(db_url, &closed_url(), args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

/// A URL on which nothing listens.
fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

/// A database URL on which nothing listens.
fn closed_db_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!(
        "postgresql://qjob:s3cret@{}/qjob",
        listener.local_addr().unwrap()
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

async fn schema_exists(pool: &PgPool) -> bool {
    sqlx::query_scalar("SELECT to_regnamespace('qjob') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn table_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn current_user() -> String {
    User::from_uid(Uid::current()).unwrap().unwrap().name
}

// ----------------------------------------------------------------------------
// admin migrate

#[sqlx::test(migrations = false)]
async fn migrate_check_changes_nothing(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let output = Sandbox::new().run(&url, &["admin", "migrate", "--check"]);
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{}", stderr(&output));
    assert!(out.contains("Pending migrations (2)"), "{out}");
    assert!(out.contains("CREATE privilege: yes"), "{out}");
    assert!(!schema_exists(&pool).await);
}

#[sqlx::test(migrations = false)]
async fn migrate_applies_and_is_idempotent(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let output = sandbox.run(&url, &["admin", "migrate", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(table_exists(&pool, "qjob.jobs").await);

    let again = sandbox.run(&url, &["admin", "migrate", "--yes"]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert!(stdout(&again).contains("up to date"), "{}", stdout(&again));
}

#[sqlx::test(migrations = false)]
async fn migrate_needs_confirmation(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    for answer in ["n\n", "\n", ""] {
        let output = sandbox.run_with_input(&url, &["admin", "migrate"], answer);
        assert_eq!(output.status.code(), Some(1), "{answer:?}");
        assert!(stderr(&output).contains("Aborted"), "{}", stderr(&output));
        assert!(!schema_exists(&pool).await, "{answer:?}");
    }
    let output = sandbox.run_with_input(&url, &["admin", "migrate"], "yes\n");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(table_exists(&pool, "qjob.jobs").await);
}

#[sqlx::test(migrations = false)]
async fn migrate_never_prints_the_password(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let host = pool.connect_options().get_host().to_owned();
    let database = pool.connect_options().get_database().unwrap().to_owned();
    let sandbox = Sandbox::new();
    let password = db_password(&pool);
    let silent = |output: &Output| {
        let (out, err) = (stdout(output), stderr(output));
        assert!(
            [password.as_str(), "s3cret"]
                .iter()
                .all(|secret| !out.contains(secret) && !err.contains(secret)),
            "{out}{err}"
        );
    };

    for args in [
        &["admin", "migrate", "--check"][..],
        &["admin", "migrate", "--yes"],
    ] {
        let output = sandbox.run(&url, args);
        silent(&output);
        assert!(stdout(&output).contains(&host) && stdout(&output).contains(&database));
    }
    let output = sandbox.run(&closed_db_url(), &["admin", "migrate", "--yes"]);
    assert_eq!(output.status.code(), Some(1));
    silent(&output);
    assert!(stderr(&output).starts_with("error: Cannot connect to the database"));

    let invalid = sandbox.run(
        "postgresql://qjob:s3cret@host:notaport/db",
        &["admin", "migrate"],
    );
    assert_eq!(invalid.status.code(), Some(1));
    silent(&invalid);
}

#[sqlx::test(migrations = false)]
async fn migrate_prompt_and_lock_paths_never_print_the_password(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let password = db_password(&pool);
    let silent = |output: &Output| {
        let (out, err) = (stdout(output), stderr(output));
        assert!(
            !out.contains(&password) && !err.contains(&password),
            "{out}{err}"
        );
    };
    let declined = sandbox.run_with_input(&url, &["admin", "migrate"], "n\n");
    assert_eq!(declined.status.code(), Some(1));
    silent(&declined);
    let lock = SchedulerLock::try_acquire(&url).await.unwrap().unwrap();
    let refused = sandbox.run(&url, &["admin", "migrate", "--yes"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(stderr(&refused).contains("scheduler is running"));
    silent(&refused);
    lock.release().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn migrate_refuses_while_scheduler_runs(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let lock = SchedulerLock::try_acquire(&url).await.unwrap().unwrap();
    let output = Sandbox::new().run(&url, &["admin", "migrate", "--yes"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("scheduler is running"),
        "{}",
        stderr(&output)
    );
    assert!(!schema_exists(&pool).await);

    let check = Sandbox::new().run(&url, &["admin", "migrate", "--check"]);
    assert_eq!(check.status.code(), Some(0), "--check takes no lock");
    lock.release().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn migrate_reports_legacy_tables(pool: PgPool) {
    sqlx::query("CREATE TABLE public.jobs (id text)")
        .execute(&pool)
        .await
        .unwrap();
    let url = fresh_db(&pool).await;
    let output = Sandbox::new().run(&url, &["admin", "migrate", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("left untouched"),
        "{}",
        stdout(&output)
    );
    assert!(table_exists(&pool, "public.jobs").await);
}

// ----------------------------------------------------------------------------
// admin daemon

#[sqlx::test(migrations = false)]
async fn daemon_refuses_outdated_schema(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let output = Sandbox::new().run(&url, &["admin", "daemon", "--port", "0"]);
    assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(err.contains("qjob admin migrate"), "{err}");
    assert!(!err.contains(&db_password(&pool)), "{err}");
}

#[sqlx::test(migrations = false)]
async fn daemon_reads_the_database_from_the_env_file(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let env_file = sandbox.path("env");
    std::fs::write(&env_file, format!("QJOB_DB_URL={url}\n")).unwrap();
    let mut command = sandbox.command(&closed_db_url(), &closed_url(), &[]);
    command.env_remove("QJOB_DB_URL");
    let output = command
        .args(["admin", "daemon", "--port", "0", "--env-file"])
        .arg(&env_file)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    assert!(stderr(&output).contains("qjob admin migrate"));
}

#[test]
fn daemon_with_a_broken_env_file_is_a_configuration_error() {
    let sandbox = Sandbox::new();
    let env_file = sandbox.path("env");
    std::fs::write(
        &env_file,
        "QJOB_DB_URL=postgresql://qjob:s3cret pw@127.0.0.1/qjob\n",
    )
    .unwrap();
    let output = sandbox
        .command(&closed_db_url(), &closed_url(), &[])
        .args(["admin", "daemon", "--port", "0", "--env-file"])
        .arg(&env_file)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        format!("error: Cannot parse line 1 of {}.\n", env_file.display())
    );
}

#[test]
fn daemon_needs_the_database_url() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.command("unused", &closed_url(), &["admin", "daemon", "--port", "0"]);
    command.env_remove("QJOB_DB_URL");
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(78));
    assert!(
        stderr(&output).contains("QJOB_DB_URL"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn daemon_rejects_unknown_log_level() {
    let output = Sandbox::new().run(
        &closed_db_url(),
        &["admin", "daemon", "--log-level", "loud"],
    );
    assert_eq!(output.status.code(), Some(2));
    let err = stderr(&output);
    assert!(err.contains("loud"), "{err}");
    assert!(!err.contains("connect"), "{err}");
}

#[test]
fn daemon_rejects_a_non_positive_poll_interval() {
    for value in ["0", "-1", "0.0", "nan", "abc", "1e-10", "1e300"] {
        let output = Sandbox::new().run(
            &closed_db_url(),
            &["admin", "daemon", "--poll-interval", value],
        );
        assert_eq!(output.status.code(), Some(2), "{value}");
        assert!(!stderr(&output).contains("connect"), "{value}");
    }
}

#[test]
fn daemon_rejects_half_a_tls_pair() {
    let output = Sandbox::new().run(
        &closed_db_url(),
        &[
            "admin",
            "daemon",
            "--port",
            "0",
            "--tls-cert",
            "/nonexistent.pem",
        ],
    );
    assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("QJOB_TLS_KEY"),
        "{}",
        stderr(&output)
    );
}

// ----------------------------------------------------------------------------
// admin create-token

#[sqlx::test(migrations = false)]
async fn create_token_writes_file(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let token_path = sandbox.path("nested/qjob/token");
    let user = current_user();
    let run = || {
        let mut command = sandbox.command(&url, &closed_url(), &["admin", "create-token", &user]);
        command.env("QJOB_TOKEN_PATH", &token_path);
        command.output().unwrap()
    };

    let output = run();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let token = std::fs::read_to_string(&token_path).unwrap();
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()), "{token}");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&token_path), 0o600);
    assert_eq!(mode(token_path.parent().unwrap()), 0o700);
    let out = stdout(&output);
    assert!(out.contains(&format!("Token for {user}: {token}")), "{out}");
    assert!(out.contains(&format!("Token saved to {}", token_path.display())));
    let stored: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM qjob.tokens WHERE username = $1 AND token_hash = $2)",
    )
    .bind(&user)
    .bind(hash_token(&token))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(stored);

    let second = run();
    assert_eq!(second.status.code(), Some(1));
    assert_eq!(
        stderr(&second),
        format!("error: User '{user}' already has a token. Revoke it first.\n")
    );
    assert_eq!(std::fs::read_to_string(&token_path).unwrap(), token);
    let leftovers = std::fs::read_dir(token_path.parent().unwrap())
        .unwrap()
        .count();
    assert_eq!(leftovers, 1, "no temporary file stays behind");
}

#[sqlx::test(migrations = false)]
async fn create_token_replaces_a_wide_token_file(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let token_path = sandbox.path("token");
    std::fs::write(&token_path, "old").unwrap();
    std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let output = sandbox
        .command(
            &url,
            &closed_url(),
            &["admin", "create-token", &current_user()],
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let meta = std::fs::metadata(&token_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&token_path).unwrap().len(), 64);
}

#[sqlx::test(migrations = false)]
async fn create_token_needs_a_migrated_database(pool: PgPool) {
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let output = sandbox.run(&url, &["admin", "create-token", &current_user()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("qjob admin migrate"),
        "{}",
        stderr(&output)
    );
    assert!(!sandbox.path("token").exists());
}

#[sqlx::test(migrations = false)]
async fn create_token_rejects_an_unknown_user(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let url = fresh_db(&pool).await;
    let output = Sandbox::new().run(&url, &["admin", "create-token", "no-such-user-qjob-x"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: OS user 'no-such-user-qjob-x' does not exist.\n"
    );
}

// ----------------------------------------------------------------------------
// admin set-resources, list-jobs, help

#[test]
fn set_resources_and_list_jobs_parse_their_arguments() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("token"), "test-token\n").unwrap();
    let db = closed_db_url();
    // Accepted arguments get as far as the connection to the (closed) API.
    for args in [
        &[
            "admin",
            "set-resources",
            "--gpu-ids",
            "0,1,2",
            "--enforce-mem",
            "on",
        ][..],
        &["admin", "set-resources", "--enforce-mem", "off"],
        &[
            "admin",
            "set-resources",
            "--mem",
            "64G",
            "--max-walltime",
            "48:00:00",
        ],
        &["admin", "set-resources", "--gpu-ids", ""],
        &["admin", "list-jobs"],
        &["admin", "list-jobs", "--status", "queued"],
    ] {
        let output = sandbox.run(&db, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).starts_with("error: Cannot connect to the qjob API"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    // Rejected before any request.
    for (args, message) in [
        (
            &["admin", "set-resources"][..],
            "error: specify at least one of --cpus, --gpus, --gpu-ids, --mem, --max-walltime, \
             --enforce-mem, --reservation-mode, --reservation-max-gpus, --reservation-max-time.\n",
        ),
        (
            &["admin", "set-resources", "--gpu-ids", "0,-1"],
            "error: GPU IDs must be greater than or equal to 0.\n",
        ),
        (
            &["admin", "set-resources", "--gpu-ids", "0,x"],
            "error: GPU ID must be an integer, got 'x'.\n",
        ),
        (
            &["admin", "set-resources", "--gpu-ids", "1,1"],
            "error: GPU IDs must not contain duplicates.\n",
        ),
        (
            &["admin", "set-resources", "--mem", "lots"],
            "error: Invalid --mem value: 'lots'  (e.g. 8G, 512M, 2048)\n",
        ),
    ] {
        let output = sandbox.run(&db, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), message, "{args:?}");
    }
    for args in [
        &["admin", "set-resources", "--enforce-mem", "maybe"][..],
        &["admin", "set-resources", "--cpus", "-3"],
        &["admin", "set-resources", "--cpus", "many"],
    ] {
        assert_eq!(sandbox.run(&db, args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn admin_help_lists_the_commands() {
    let output = Sandbox::new().run(&closed_db_url(), &["admin", "--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    for name in [
        "migrate",
        "create-token",
        "init-token",
        "set-resources",
        "list-jobs",
        "daemon",
    ] {
        assert!(help.contains(name), "{name} missing from {help}");
    }
    assert!(help.contains("List all jobs from all users (admin view)."));
    assert!(help.contains("Update the available resource limits."));
}

#[test]
fn internal_is_not_in_the_help() {
    let output = Sandbox::new().run(&closed_db_url(), &["--help"]);
    assert!(!stdout(&output).contains("hold"));
}

// ----------------------------------------------------------------------------
// admin create-token: other users and failures

#[test]
fn create_token_for_another_user_needs_root_and_ignores_the_token_path() {
    if Uid::current().is_root() {
        return;
    }
    let sandbox = Sandbox::new();
    let own = sandbox.path("my-own-token");
    std::fs::write(&own, "mine").unwrap();
    let mut command = sandbox.command(
        &closed_db_url(),
        &closed_url(),
        &["admin", "create-token", "root"],
    );
    command.env("QJOB_TOKEN_PATH", &own);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: Only root can create a token for another user ('root').\n"
    );
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "mine");
}

#[sqlx::test(migrations = false)]
async fn create_token_rolls_back_when_the_file_cannot_be_written(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let url = fresh_db(&pool).await;
    let sandbox = Sandbox::new();
    let user = current_user();
    let blocker = sandbox.path("a-regular-file");
    std::fs::write(&blocker, "x").unwrap();
    let run = |path: &Path| {
        let mut command = sandbox.command(&url, &closed_url(), &["admin", "create-token", &user]);
        command.env("QJOB_TOKEN_PATH", path);
        command.output().unwrap()
    };

    let failed = run(&blocker.join("token"));
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        stderr(&failed).starts_with("error: Cannot write the token file"),
        "{}",
        stderr(&failed)
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM qjob.tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);

    let good = sandbox.path("good/token");
    let retry = run(&good);
    assert_eq!(retry.status.code(), Some(0), "{}", stderr(&retry));
    assert_eq!(std::fs::read_to_string(&good).unwrap().len(), 64);
}
