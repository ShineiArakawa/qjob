use qjob_core::job::{FailReason, JobStatus};
use rstest::rstest;
use serde_json::json;

use crate::auth::TokenResponse;
use crate::job::{
    DEFAULT_JOB_LIST_LIMIT, DEFAULT_LOG_MAX_BYTES, JobListQuery, JobLogQuery, JobResponse,
};
use crate::problem::Problem;
use crate::reservation::{
    BlockerResponse, ReservationCreateRequest, ReservationListResponse, ReservationMode,
    ReservationResponse, ReservationStatus, ReservationUpdateRequest, WaitReason,
};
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
        reservation: Some("night".into()),
        wait_reason: Some(WaitReason::ExceedsReservation),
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
    assert_eq!(job.reservation, None);
    assert_eq!(job.wait_reason, None);

    let res: ResourceResponse = serde_json::from_value(json!({
        "total_cpus": 8, "total_gpus": 2, "total_mem_mb": 100, "max_walltime_sec": null,
        "gpu_ids": [0, 1], "used_cpus": 0, "used_gpus": 0, "used_mem_mb": 0
    }))
    .unwrap();
    assert!(res.free_gpu_ids.is_empty() && res.numa_nodes.is_empty());
    assert_eq!(res.max_contiguous_free_gpus, 0);
    assert!(!res.enforce_mem && !res.mem_enforced);
    assert_eq!(res.reservation_mode, ReservationMode::Admin);
    assert_eq!(res.reservation_max_gpus, None);
    assert_eq!(res.reservation_max_sec, None);
    assert_eq!(res.shared, None);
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
        "At least one of total_cpus, total_gpus, gpu_ids, total_mem_mb, max_walltime_sec, \
         enforce_mem, reservation_mode, reservation_max_gpus, reservation_max_sec must be set."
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

fn ts(text: &str) -> jiff::Timestamp {
    text.parse().unwrap()
}

#[test]
fn pending_reservation_json_shape() {
    let reservation = ReservationResponse {
        name: "night".into(),
        owner: "alice".into(),
        members: vec!["alice".into(), "bob".into()],
        gpu_ids: vec![2, 3],
        cpu_ids: vec![8, 9, 10, 11],
        mem_mb: 65536,
        status: ReservationStatus::Pending,
        created_at: ts("2026-01-02T03:04:05Z"),
        activated_at: None,
        expires_at: None,
        duration_sec: Some(7200),
        used_gpus: 0,
        used_cpus: 0,
        used_mem_mb: 0,
        free_gpu_ids: vec![],
        blockers: vec![BlockerResponse {
            job_id: "j7".into(),
            user: "carol".into(),
            gpus: vec![3],
            cpus: vec![10, 11],
            ends_by: Some(ts("2026-01-02T05:00:00Z")),
        }],
        mem_shortfall_mb: 1024,
        ready_by: None,
    };
    insta::assert_json_snapshot!(reservation);
    let text = serde_json::to_string(&reservation).unwrap();
    assert_eq!(
        serde_json::from_str::<ReservationResponse>(&text).unwrap(),
        reservation
    );
}

#[test]
fn reservation_list_json_shape() {
    let list = ReservationListResponse {
        reservations: vec![],
        mode: ReservationMode::SelfService,
        max_gpus: Some(4),
        max_sec: None,
    };
    assert_eq!(
        serde_json::to_value(&list).unwrap(),
        json!({"reservations": [], "mode": "self", "max_gpus": 4, "max_sec": null})
    );
}

#[test]
fn enums_use_their_wire_names() {
    assert_eq!(json!(ReservationStatus::Pending), json!("pending"));
    assert_eq!(json!(ReservationStatus::Active), json!("active"));
    assert_eq!(json!(ReservationMode::Admin), json!("admin"));
    assert_eq!(json!(ReservationMode::SelfService), json!("self"));
    assert_eq!(
        json!(WaitReason::ReservationPending),
        json!("reservation_pending")
    );
    assert_eq!(
        json!(WaitReason::ExceedsReservation),
        json!("exceeds_reservation")
    );
    assert_eq!(json!(WaitReason::ExceedsShared), json!("exceeds_shared"));
    let mode: ReservationMode = serde_json::from_value(json!("self")).unwrap();
    assert_eq!(mode, ReservationMode::SelfService);
    assert_eq!(ReservationMode::default(), ReservationMode::Admin);
}

#[test]
fn mode_converts_to_and_from_core() {
    use qjob_core::reservation::ReservationMode as Core;
    for (api, core) in [
        (ReservationMode::Admin, Core::Admin),
        (ReservationMode::SelfService, Core::SelfService),
    ] {
        assert_eq!(Core::from(api), core);
        assert_eq!(ReservationMode::from(core), api);
    }
}

#[test]
fn wait_reason_converts_from_core() {
    use qjob_core::scope::WaitReason as Core;
    for (core, api) in [
        (Core::ReservationPending, WaitReason::ReservationPending),
        (Core::ExceedsReservation, WaitReason::ExceedsReservation),
        (Core::ExceedsShared, WaitReason::ExceedsShared),
    ] {
        assert_eq!(WaitReason::from(core), api);
    }
}

#[test]
fn reservation_requests_omit_unset_fields() {
    let create = ReservationCreateRequest {
        gpus: Some(2),
        forever: true,
        ..ReservationCreateRequest::default()
    };
    assert_eq!(
        serde_json::to_value(&create).unwrap(),
        json!({"members": [], "gpus": 2, "forever": true})
    );
    let update: ReservationUpdateRequest =
        serde_json::from_value(json!({"until": "2026-01-02T03:04:05"})).unwrap();
    assert_eq!(update.until, Some(ts("2026-01-02T03:04:05Z")));
    assert!(update.add_members.is_empty() && !update.forever);
}

fn create(value: serde_json::Value) -> ReservationCreateRequest {
    serde_json::from_value(value).unwrap()
}

#[rstest]
#[case::gpu_ids_forever(json!({"gpu_ids": [0, 1], "forever": true}))]
#[case::gpus_for_sec(json!({"gpus": 2, "for_sec": 3600}))]
#[case::gpus_until(json!({"gpus": 1, "until": "2030-01-01T00:00:00Z"}))]
#[case::everything(json!({
    "name": "n", "owner": "o", "members": ["m"], "gpu_ids": [0], "cpus": 4, "mem_mb": 1024,
    "for_sec": 1
}))]
#[case::at_the_bounds(json!({"gpus": 1024, "cpus": 8192, "mem_mb": 2_147_483_647, "for_sec": 2_147_483_647}))]
#[case::largest_gpu_id(json!({"gpu_ids": [2_147_483_647], "forever": true}))]
fn create_accepts(#[case] body: serde_json::Value) {
    assert_eq!(create(body).validate(), Ok(()));
}

#[rstest]
#[case::no_gpu_spec(json!({"forever": true}), "Exactly one of gpu_ids and gpus must be set.")]
#[case::both_gpu_specs(
    json!({"gpu_ids": [0], "gpus": 1, "forever": true}),
    "Exactly one of gpu_ids and gpus must be set."
)]
#[case::no_deadline(json!({"gpus": 1}), "Exactly one of until, for_sec and forever must be set.")]
#[case::two_deadlines(
    json!({"gpus": 1, "for_sec": 5, "forever": true}),
    "Exactly one of until, for_sec and forever must be set."
)]
#[case::three_deadlines(
    json!({"gpus": 1, "for_sec": 5, "forever": true, "until": "2030-01-01T00:00:00Z"}),
    "Exactly one of until, for_sec and forever must be set."
)]
#[case::empty_gpu_ids(json!({"gpu_ids": [], "forever": true}), "gpu_ids must not be empty.")]
#[case::zero_gpus(json!({"gpus": 0, "forever": true}), "gpus must be greater than 0.")]
#[case::duplicate_gpu_ids(
    json!({"gpu_ids": [1, 0, 1], "forever": true}),
    "gpu_ids must not contain duplicates."
)]
#[case::zero_cpus(json!({"gpus": 1, "forever": true, "cpus": 0}), "cpus must be greater than 0.")]
#[case::zero_mem(json!({"gpus": 1, "forever": true, "mem_mb": 0}), "mem_mb must be greater than 0.")]
#[case::zero_for_sec(json!({"gpus": 1, "for_sec": 0}), "for_sec must be greater than 0.")]
#[case::too_many_gpus(json!({"gpus": 1025, "forever": true}), "gpus must be at most 1024.")]
#[case::too_many_cpus(json!({"gpus": 1, "forever": true, "cpus": 8193}), "cpus must be at most 8192.")]
#[case::too_much_mem(
    json!({"gpus": 1, "forever": true, "mem_mb": 2_147_483_648_u32}),
    "mem_mb must be at most 2147483647."
)]
#[case::too_long(
    json!({"gpus": 1, "for_sec": 2_147_483_648_u32}),
    "for_sec must be at most 2147483647."
)]
#[case::gpu_id_too_large(
    json!({"gpu_ids": [0, 2_147_483_648_u32], "forever": true}),
    "gpu_ids must be at most 2147483647."
)]
fn create_refuses(#[case] body: serde_json::Value, #[case] message: &str) {
    assert_eq!(create(body).validate().unwrap_err(), message);
}

#[test]
fn create_refuses_too_many_gpu_ids() {
    let ids: Vec<u32> = (0..1025).collect();
    let err = create(json!({"gpu_ids": ids, "forever": true}))
        .validate()
        .unwrap_err();
    assert_eq!(err, "gpu_ids must name at most 1024 GPUs.");
}

fn change(value: serde_json::Value) -> ReservationUpdateRequest {
    serde_json::from_value(value).unwrap()
}

#[rstest]
#[case::gpu_ids(json!({"gpu_ids": [3, 1]}))]
#[case::cpus(json!({"cpus": 8}))]
#[case::mem(json!({"mem_mb": 512}))]
#[case::until(json!({"until": "2030-01-01T00:00:00Z"}))]
#[case::for_sec(json!({"for_sec": 60}))]
#[case::forever(json!({"forever": true}))]
#[case::add(json!({"add_members": ["bob"]}))]
#[case::remove(json!({"remove_members": ["bob"]}))]
fn update_accepts(#[case] body: serde_json::Value) {
    assert_eq!(change(body).validate(), Ok(()));
}

#[rstest]
#[case::nothing(
    json!({}),
    "At least one of gpu_ids, cpus, mem_mb, until, for_sec, forever, add_members, remove_members must be set."
)]
#[case::forever_false(
    json!({"forever": false}),
    "At least one of gpu_ids, cpus, mem_mb, until, for_sec, forever, add_members, remove_members must be set."
)]
#[case::two_deadlines(
    json!({"for_sec": 5, "forever": true}),
    "At most one of until, for_sec and forever may be set."
)]
#[case::until_and_for_sec(
    json!({"for_sec": 5, "until": "2030-01-01T00:00:00Z"}),
    "At most one of until, for_sec and forever may be set."
)]
#[case::empty_gpu_ids(json!({"gpu_ids": []}), "gpu_ids must not be empty.")]
#[case::duplicate_gpu_ids(json!({"gpu_ids": [2, 2]}), "gpu_ids must not contain duplicates.")]
#[case::zero_cpus(json!({"cpus": 0}), "cpus must be greater than 0.")]
#[case::zero_mem(json!({"mem_mb": 0}), "mem_mb must be greater than 0.")]
#[case::zero_for_sec(json!({"for_sec": 0}), "for_sec must be greater than 0.")]
#[case::too_many_cpus(json!({"cpus": 8193}), "cpus must be at most 8192.")]
#[case::too_much_mem(json!({"mem_mb": 2_147_483_648_u32}), "mem_mb must be at most 2147483647.")]
#[case::too_long(json!({"for_sec": 2_147_483_648_u32}), "for_sec must be at most 2147483647.")]
fn update_refuses(#[case] body: serde_json::Value, #[case] message: &str) {
    assert_eq!(change(body).validate().unwrap_err(), message);
}

#[test]
fn resource_update_reservation_settings() {
    assert_eq!(
        update(json!({"reservation_mode": "self"})).reservation_mode,
        Some(ReservationMode::SelfService)
    );
    for body in [
        json!({"reservation_mode": "self"}),
        json!({"reservation_max_gpus": 0}),
        json!({"reservation_max_sec": 0}),
        json!({"reservation_max_gpus": 1024, "reservation_max_sec": 2_147_483_647}),
    ] {
        assert_eq!(update(body).validate(), Ok(()));
    }
    assert_eq!(
        update(json!({"reservation_max_gpus": 1025}))
            .validate()
            .unwrap_err(),
        "reservation_max_gpus must be at most 1024."
    );
    assert_eq!(
        update(json!({"reservation_max_sec": 2_147_483_648_u32}))
            .validate()
            .unwrap_err(),
        "reservation_max_sec must be at most 2147483647."
    );
    let unset = serde_json::to_value(update(json!({"total_cpus": 1}))).unwrap();
    assert_eq!(unset, json!({"total_cpus": 1}));
}
