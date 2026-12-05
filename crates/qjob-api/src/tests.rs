use qjob_core::job::{FailReason, JobStatus};
use serde_json::json;

use crate::auth::TokenResponse;
use crate::job::{
    DEFAULT_JOB_LIST_LIMIT, DEFAULT_LOG_MAX_BYTES, JobListQuery, JobLogQuery, JobResponse,
};
use crate::problem::Problem;
use crate::resource::{ResourceResponse, ResourceUpdateRequest};

fn python_job() -> serde_json::Value {
    json!({
        "id": "j1", "user": "u", "name": null, "status": "queued",
        "req_cpus": 1, "req_gpus": 0, "req_mem_mb": 10, "priority": 50,
        "submitted_at": "2026-01-02T03:04:05Z", "started_at": null, "finished_at": null,
        "exit_code": null, "log_stdout": null, "log_stderr": null, "workdir": null
    })
}

#[test]
fn job_response_json_shape() {
    let job = JobResponse {
        id: "j1".into(),
        user: "u".into(),
        name: Some("n".into()),
        status: JobStatus::Running,
        req_cpus: 4,
        req_gpus: 2,
        req_mem_mb: 1024,
        priority: 50,
        submitted_at: Some("2026-01-02T03:04:05Z".parse().unwrap()),
        started_at: Some("2026-01-02T03:04:06Z".parse().unwrap()),
        finished_at: None,
        exit_code: Some(0),
        log_stdout: Some("/l/out".into()),
        log_stderr: Some("/l/err".into()),
        workdir: Some("/w".into()),
        walltime_sec: Some(3600),
        assigned_cpus: vec![0, 1],
        assigned_gpus: vec![0, 1],
        fail_reason: Some(FailReason::Walltime),
        peak_mem_mb: Some(512),
        script_path: Some("/w/job.sh".into()),
    };
    insta::assert_json_snapshot!(job);
}

#[test]
fn old_server_payload_is_accepted() {
    let job: JobResponse = serde_json::from_value(python_job()).unwrap();
    assert_eq!(job.walltime_sec, None);
    assert!(job.assigned_cpus.is_empty() && job.assigned_gpus.is_empty());
    assert_eq!(job.fail_reason, None);
    assert_eq!(job.peak_mem_mb, None);
    assert_eq!(job.script_path, None);

    let res: ResourceResponse = serde_json::from_value(json!({
        "total_cpus": 8, "total_gpus": 2, "total_mem_mb": 100, "max_walltime_sec": null,
        "gpu_ids": [0, 1], "used_cpus": 0, "used_gpus": 0, "used_mem_mb": 0
    }))
    .unwrap();
    assert!(res.free_gpu_ids.is_empty() && res.numa_nodes.is_empty());
    assert_eq!(res.max_contiguous_free_gpus, 0);
    assert!(!res.enforce_mem && !res.mem_enforced);
}

#[test]
fn unknown_fields_are_ignored() {
    let mut value = python_job();
    value["from_the_future"] = json!(1);
    assert!(serde_json::from_value::<JobResponse>(value).is_ok());
}

fn update(value: serde_json::Value) -> ResourceUpdateRequest {
    serde_json::from_value(value).unwrap()
}

#[test]
fn validate_messages() {
    assert_eq!(
        update(json!({})).validate().unwrap_err(),
        "At least one of total_cpus, total_gpus, gpu_ids, total_mem_mb, max_walltime_sec must be set."
    );
    assert!(update(json!({"enforce_mem": false})).validate().is_ok());
    assert!(
        update(json!({"enforce_mem": true, "total_cpus": 2}))
            .validate()
            .is_ok()
    );
    assert!(update(json!({"total_gpus": 0})).validate().is_ok());
    assert_eq!(
        update(json!({"gpu_ids": [0, 0]})).validate().unwrap_err(),
        "gpu_ids must not contain duplicates."
    );
    assert_eq!(
        update(json!({"total_gpus": 3, "gpu_ids": [0, 1]}))
            .validate()
            .unwrap_err(),
        "total_gpus must match the number of gpu_ids when both are set."
    );
    for field in ["total_cpus", "total_mem_mb", "max_walltime_sec"] {
        let err = update(json!({ field: 0 })).validate().unwrap_err();
        assert_eq!(err, format!("{field} must be greater than 0."));
    }
}

#[test]
fn validate_upper_bounds() {
    let refused = |body: serde_json::Value| update(body).validate().unwrap_err();
    for field in ["total_mem_mb", "max_walltime_sec"] {
        assert!(update(json!({ field: 2_147_483_647 })).validate().is_ok());
        let err = refused(json!({ field: 2_147_483_648_u32 }));
        assert_eq!(err, format!("{field} must be at most 2147483647."));
    }
    assert!(update(json!({"total_cpus": 8192})).validate().is_ok());
    assert_eq!(
        refused(json!({"total_cpus": 8193})),
        "total_cpus must be at most 8192."
    );
    assert!(update(json!({"total_gpus": 1024})).validate().is_ok());
    assert_eq!(
        refused(json!({"total_gpus": 1025})),
        "total_gpus must be at most 1024."
    );
    let ids = |n: u32| (0..n).collect::<Vec<u32>>();
    assert!(update(json!({ "gpu_ids": ids(1024) })).validate().is_ok());
    assert_eq!(
        refused(json!({ "gpu_ids": ids(1025) })),
        "gpu_ids must name at most 1024 GPUs."
    );
    assert!(
        update(json!({"gpu_ids": [2_147_483_647]}))
            .validate()
            .is_ok()
    );
    assert_eq!(
        refused(json!({"gpu_ids": [0, 2_147_483_648_u32]})),
        "gpu_ids must be at most 2147483647."
    );
}

#[test]
fn problem_reads_detail_only_payload() {
    let problem: Problem = serde_json::from_str(r#"{"detail":"x"}"#).unwrap();
    assert_eq!(problem.detail, "x");
    assert_eq!(problem.type_, "about:blank");
    assert_eq!(problem.status, 0);
}

#[test]
fn job_list_query_defaults() {
    let q: JobListQuery = serde_json::from_str("{}").unwrap();
    assert_eq!(q.sort, "submitted");
    assert_eq!(q.limit, DEFAULT_JOB_LIST_LIMIT);
    assert_eq!(q.offset, 0);
    assert!(!q.all_users);
    let q: JobLogQuery = serde_json::from_str("{}").unwrap();
    assert_eq!(q.stream, "stdout");
    assert_eq!(q.max_bytes, DEFAULT_LOG_MAX_BYTES);
}

fn since(value: &serde_json::Value) -> Result<Option<jiff::Timestamp>, serde_json::Error> {
    serde_json::from_value::<JobListQuery>(json!({ "since": value })).map(|q| q.since)
}

#[test]
fn timestamps_accept_naive_python_values() {
    let utc: jiff::Timestamp = "2026-01-02T03:04:05Z".parse().unwrap();
    assert_eq!(since(&json!("2026-01-02T03:04:05")).unwrap(), Some(utc));
    assert_eq!(since(&json!("2026-01-02 03:04:05")).unwrap(), Some(utc));
    assert_eq!(
        since(&json!("2026-01-02T03:04:05.123456")).unwrap(),
        Some("2026-01-02T03:04:05.123456Z".parse().unwrap())
    );
    assert_eq!(
        since(&json!("2026-01-02T12:04:05+09:00")).unwrap(),
        Some(utc)
    );
    assert_eq!(since(&json!(null)).unwrap(), None);
    assert_eq!(
        serde_json::from_str::<JobListQuery>("{}").unwrap().since,
        None
    );
    assert!(since(&json!("yesterday")).is_err());
    assert!(since(&json!("")).is_err());

    let mut value = python_job();
    value["submitted_at"] = json!("2026-01-02T03:04:05.5");
    value.as_object_mut().unwrap().remove("started_at");
    let job: JobResponse = serde_json::from_value(value).unwrap();
    assert_eq!(
        job.submitted_at,
        Some("2026-01-02T03:04:05.5Z".parse().unwrap())
    );
    assert_eq!(job.started_at, None);
}

#[test]
fn token_response_debug_hides_the_token() {
    let response = TokenResponse {
        token: "s3cret-token".into(),
        username: "alice".into(),
    };
    let shown = format!("{response:?}");
    assert!(!shown.contains("s3cret-token"), "{shown}");
    assert!(shown.contains("alice"), "{shown}");
}
