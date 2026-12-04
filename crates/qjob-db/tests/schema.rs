//! Schema, connection and lock behaviour against a throwaway database.

use std::time::Duration;

use qjob_db::{
    DbError, SchedulerLock, SchemaStatus, can_create_schema, connect, describe_target,
    legacy_tables_present, migrate, normalize_url, schema_status,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

fn test_url(pool: &PgPool) -> String {
    let o = pool.connect_options();
    format!(
        "postgresql+psycopg://{}@{}:{}/{}",
        o.get_username(),
        o.get_host(),
        o.get_port(),
        o.get_database().unwrap()
    )
}

#[sqlx::test(migrations = false)]
async fn migrate_creates_schema_and_default_row(pool: PgPool) {
    assert!(
        matches!(schema_status(&pool).await.unwrap(), SchemaStatus::Pending(p) if p.len() == 1)
    );
    migrate(&pool).await.unwrap();
    assert_eq!(schema_status(&pool).await.unwrap(), SchemaStatus::Current);
    let (cpus, gpus, mem, wall, enforce): (i32, Vec<i32>, i32, Option<i32>, bool) =
        sqlx::query_as(
            "SELECT total_cpus, gpu_ids, total_mem_mb, max_walltime_sec, enforce_mem FROM qjob.resources",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (cpus, gpus, mem, wall, enforce),
        (1, vec![], 1024, None, true)
    );
    migrate(&pool).await.unwrap();
    assert_eq!(schema_status(&pool).await.unwrap(), SchemaStatus::Current);
}

#[sqlx::test(migrations = false)]
async fn resources_stays_a_single_row(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let second = sqlx::query("INSERT INTO qjob.resources (id) VALUES (false)")
        .execute(&pool)
        .await;
    assert!(second.is_err());
    let duplicate = sqlx::query("INSERT INTO qjob.resources (id) VALUES (true)")
        .execute(&pool)
        .await;
    assert!(duplicate.is_err());
}

#[sqlx::test(migrations = false)]
async fn unknown_applied_version_is_reported(pool: PgPool) {
    migrate(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO qjob._sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9999, 'future', true, '\\x00', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(schema_status(&pool).await.unwrap(), SchemaStatus::Unknown);
}

#[sqlx::test(migrations = false)]
async fn legacy_tables_are_detected_and_left_alone(pool: PgPool) {
    assert!(!legacy_tables_present(&pool).await.unwrap());
    sqlx::query("CREATE TABLE public.jobs (id varchar(12) PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(legacy_tables_present(&pool).await.unwrap());
    migrate(&pool).await.unwrap();
    assert!(legacy_tables_present(&pool).await.unwrap());
    assert!(can_create_schema(&pool).await.unwrap());
}

#[sqlx::test(migrations = false)]
async fn can_create_schema_follows_privilege_or_existing_schema(pool: PgPool) {
    let role = format!("qjob_test_{}", std::process::id());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE ROLE {role} NOLOGIN")))
        .execute(&pool)
        .await
        .unwrap();
    let set_role = format!("SET ROLE {role}");
    let restricted = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _| {
            let set_role = set_role.clone();
            Box::pin(async move {
                sqlx::query(sqlx::AssertSqlSafe(set_role))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    assert!(!can_create_schema(&restricted).await.unwrap());
    migrate(&pool).await.unwrap();
    assert!(can_create_schema(&restricted).await.unwrap());
    restricted.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE {role}")))
        .execute(&pool)
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn connect_accepts_the_raw_url(pool: PgPool) {
    let pooled = connect(&test_url(&pool), 2).await.unwrap();
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&pooled)
        .await
        .unwrap();
    assert_eq!(one, 1);
}

#[sqlx::test(migrations = false)]
async fn scheduler_lock_is_exclusive(pool: PgPool) {
    let url = test_url(&pool);
    let mut first = SchedulerLock::try_acquire(&url)
        .await
        .unwrap()
        .expect("first");
    assert!(first.is_alive().await);
    let name: String = sqlx::query_scalar(
        "SELECT application_name FROM pg_stat_activity \
         WHERE application_name = 'qjob-lock' AND datname = current_database()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(name, "qjob-lock");
    assert!(SchedulerLock::try_acquire(&url).await.unwrap().is_none());
    first.release().await.unwrap();
    assert!(SchedulerLock::try_acquire(&url).await.unwrap().is_some());
}

#[sqlx::test(migrations = false)]
async fn dropping_the_lock_frees_it(pool: PgPool) {
    let url = test_url(&pool);
    let lock = SchedulerLock::try_acquire(&url)
        .await
        .unwrap()
        .expect("first");
    drop(lock);
    for _ in 0..50 {
        if SchedulerLock::try_acquire(&url).await.unwrap().is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the lock was not freed after drop");
}

#[test]
fn url_is_normalized_and_described_without_credentials() {
    assert_eq!(
        normalize_url("postgresql+psycopg://u:p@h:5432/d"),
        "postgresql://u:p@h:5432/d"
    );
    assert_eq!(normalize_url("postgres://u@h/d"), "postgres://u@h/d");
    let shown = describe_target("postgresql+psycopg://alice:s3cret@db.example:6543/qjob").unwrap();
    assert!(shown.contains("db.example") && shown.contains("6543") && shown.contains("qjob"));
    assert!(!shown.contains("s3cret") && !shown.contains("alice"));
}

#[tokio::test]
async fn invalid_url_error_does_not_leak_the_url() {
    let bad = "notaurl://alice:s3cret@host:notaport/db";
    let err = describe_target(bad).unwrap_err();
    assert!(matches!(err, DbError::InvalidUrl(_)));
    assert!(!err.to_string().contains("s3cret") && !err.to_string().contains("alice"));
    let err = connect(bad, 1).await.unwrap_err();
    assert!(!err.to_string().contains("s3cret"));
    let err = SchedulerLock::try_acquire(bad).await.unwrap_err();
    assert!(!err.to_string().contains("s3cret"));
}
