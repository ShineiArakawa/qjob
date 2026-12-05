//! Plain-text views of jobs, resources and reservations.
//!
//! Every function returns the text without a trailing newline. The text depends neither on the
//! terminal nor on the host's time zone: timestamps are written in UTC, as the server sends them.

use std::borrow::Cow;
use std::fmt::Write as _;

use jiff::tz::TimeZone;
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use qjob_api::job::JobResponse;
use qjob_api::reservation::{
    BlockerResponse, ReservationListResponse, ReservationResponse, ReservationStatus,
};
use qjob_api::resource::{NumaNodeResponse, ResourceResponse};
use qjob_core::units::format_walltime;

/// Placeholder for a missing value.
const DASH: &str = "\u{2014}";
/// Longest job name shown in the table.
const NAME_WIDTH: usize = 20;

/// `text` with each control character written as `\xNN`.
///
/// Names and paths come from other users. Printed as they are, an escape sequence or a line
/// break in one could repaint the terminal or forge a row.
pub fn shown(text: &str) -> Cow<'_, str> {
    if !text.contains(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Lists jobs one per line under a header.
///
/// `show_user` adds the `USER` column. The script path comes last and is not padded, so a long
/// path only lengthens its own line; the rule under the header spans the longest line.
#[must_use]
pub fn job_table(jobs: &[JobResponse], show_user: bool) -> String {
    let id_width = jobs
        .iter()
        .map(|j| shown(&j.id).chars().count())
        .max()
        .unwrap_or(0)
        .max(2);
    let user_width = jobs
        .iter()
        .map(|j| shown(&j.user).chars().count())
        .max()
        .unwrap_or(0)
        .max(10);

    let mut header = format!("{:<id_width$}  ", "ID");
    if show_user {
        let _ = write!(header, "{:<user_width$}  ", "USER");
    }
    let _ = write!(
        header,
        "{:<NAME_WIDTH$}  {:<10}  {:>3}  {:>3}  {:>3}  SCRIPT",
        "NAME", "STATUS", "CPU", "GPU", "PRI"
    );
    let mut rows = Vec::with_capacity(jobs.len());
    for job in jobs {
        let name: String = shown(job.name.as_deref().unwrap_or(""))
            .chars()
            .take(NAME_WIDTH)
            .collect();
        let mut line = format!("{:<id_width$}  ", shown(&job.id));
        if show_user {
            let _ = write!(line, "{:<user_width$}  ", shown(&job.user));
        }
        let _ = write!(
            line,
            "{name:<NAME_WIDTH$}  {:<10}  {:>3}  {:>3}  {:>3}  {}",
            job.status.as_str(),
            job.req_cpus,
            job.req_gpus,
            job.priority,
            shown(or_dash(job.script_path.as_deref()))
        );
        rows.push(line);
    }
    let width = rows
        .iter()
        .chain([&header])
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0);
    [header, "-".repeat(width)]
        .into_iter()
        .chain(rows)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Shows every field of one job as `Label : value` lines.
///
/// Walltime, the fail reason and the peak memory are left out when the job has none; the
/// assigned CPU and GPU IDs follow the requested counts.
#[must_use]
pub fn job_detail(job: &JobResponse) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        ("ID", shown(&job.id).into_owned()),
        ("Name", shown(or_dash(job.name.as_deref())).into_owned()),
        ("User", shown(&job.user).into_owned()),
        ("Status", job.status.as_str().to_owned()),
        ("CPUs", with_ids(job.req_cpus, &job.assigned_cpus)),
        ("GPUs", with_ids(job.req_gpus, &job.assigned_gpus)),
        ("Memory", format!("{} MB", job.req_mem_mb)),
    ];
    if job.walltime_sec.is_some() {
        rows.push(("Walltime", format_walltime(job.walltime_sec)));
    }
    rows.extend([
        ("Priority", job.priority.to_string()),
        ("Submitted", format_time(job.submitted_at)),
        ("Started", format_time(job.started_at)),
        ("Finished", format_time(job.finished_at)),
        (
            "Exit code",
            job.exit_code
                .map_or_else(|| DASH.to_owned(), |c| c.to_string()),
        ),
    ]);
    if let Some(reason) = job.fail_reason {
        rows.push(("Fail reason", reason.as_str().to_owned()));
    }
    if let Some(peak) = job.peak_mem_mb {
        rows.push(("Peak memory", format!("{peak} MB")));
    }
    rows.extend(
        [
            ("Script", &job.script_path),
            ("Workdir", &job.workdir),
            ("Stdout log", &job.log_stdout),
            ("Stderr log", &job.log_stderr),
        ]
        .map(|(label, value)| (label, shown(or_dash(value.as_deref())).into_owned())),
    );
    rows.iter()
        .map(|(label, value)| format!("{label:<12} : {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Shows totals, usage and free capacity, with a per-node table when there are several NUMA nodes.
#[must_use]
pub fn resources_view(res: &ResourceResponse) -> String {
    let mut lines = vec![
        format!(
            "{:<12}  {:>10}  {:>8}  {:>8}",
            "RESOURCE", "TOTAL", "USED", "FREE"
        ),
        "-".repeat(44),
        usage_row("CPUs", res.total_cpus, res.used_cpus),
        usage_row("GPUs", res.total_gpus, res.used_gpus),
    ];
    if !res.gpu_ids.is_empty() {
        lines.push(format!("{:<12}  {:>10}", "GPU IDs", id_list(&res.gpu_ids)));
    }
    lines.push(format!(
        "{:<12}  {:>10}",
        "Free GPU IDs",
        id_list(&res.free_gpu_ids)
    ));
    lines.push(format!(
        "{:<12}  {:>10}  (largest run of consecutive free GPU IDs)",
        "GPU block", res.max_contiguous_free_gpus
    ));
    lines.push(usage_row("Memory(MB)", res.total_mem_mb, res.used_mem_mb));
    let limit = match (res.enforce_mem, res.mem_enforced) {
        (false, _) => "off",
        (true, true) => "on",
        (true, false) => "on (not enforced: memory cgroup unavailable)",
    };
    lines.push(format!("{:<12}  {limit:>10}", "Memory limit"));
    lines.push(format!(
        "{:<12}  {:>10}",
        "Walltime",
        format_walltime(res.max_walltime_sec)
    ));
    if res.numa_nodes.len() >= 2 {
        lines.push(String::new());
        lines.extend(numa_table(&res.numa_nodes));
    }
    lines.join("\n")
}

/// Lists reservations one per line under a header, or says there are none.
///
/// Below a pending reservation come the jobs that hold it up, the memory it waits for and when
/// it should be ready, indented to the `STATE` column.
#[must_use]
pub fn reservation_table(list: &ReservationListResponse) -> String {
    if list.reservations.is_empty() {
        return "No reservations.".to_owned();
    }
    let header = [
        "NAME", "OWNER", "MEMBERS", "STATE", "GPUS", "CPUS", "MEM", "UNTIL",
    ]
    .map(str::to_owned);
    let rows: Vec<[String; 8]> = list
        .reservations
        .iter()
        .map(|r| {
            [
                shown(&r.name).into_owned(),
                shown(&r.owner).into_owned(),
                members(r),
                status_name(r.status).to_owned(),
                id_ranges(&r.gpu_ids),
                id_ranges(&r.cpu_ids),
                mem_size(r.mem_mb),
                until(r, format_minute),
            ]
        })
        .collect();
    let widths: [usize; 8] = std::array::from_fn(|i| {
        rows.iter()
            .chain([&header])
            .map(|r| r[i].chars().count())
            .max()
            .unwrap_or(0)
    });
    let render = |row: &[String; 8]| {
        let cells: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        cells.join("  ").trim_end().to_owned()
    };
    let head = render(&header);
    let lines: Vec<String> = rows.iter().map(render).collect();
    let width = lines
        .iter()
        .chain([&head])
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0);
    let indent = " ".repeat(widths[..3].iter().map(|w| w + 2).sum());
    let mut body = Vec::new();
    for (r, line) in list.reservations.iter().zip(lines) {
        body.push(line);
        if r.status == ReservationStatus::Pending {
            let mut notes: Vec<String> = r
                .blockers
                .iter()
                .map(|b| format!("waiting for {}", blocker(b)))
                .collect();
            if r.mem_shortfall_mb > 0 {
                notes.push(format!(
                    "waiting for {} of shared memory",
                    mem_size(r.mem_shortfall_mb)
                ));
            }
            notes.push(estimate(r, |at| format_minute(minute_up(at))));
            body.extend(notes.into_iter().map(|note| format!("{indent}{note}")));
        }
    }
    [head, "-".repeat(width)]
        .into_iter()
        .chain(body)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Shows one reservation as `Label : value` lines; a pending one adds what it waits for.
#[must_use]
pub fn reservation_detail(r: &ReservationResponse) -> String {
    let full = |time| format_time(Some(time));
    let mut rows: Vec<(&str, String)> = vec![
        ("Name", shown(&r.name).into_owned()),
        ("Owner", shown(&r.owner).into_owned()),
        ("Members", members(r)),
        ("Status", status_name(r.status).to_owned()),
        (
            "GPUs",
            format!(
                "{} ({} in use, free: {})",
                id_ranges(&r.gpu_ids),
                r.used_gpus,
                id_ranges(&r.free_gpu_ids)
            ),
        ),
        (
            "CPUs",
            format!("{} ({} in use)", id_ranges(&r.cpu_ids), r.used_cpus),
        ),
        (
            "Memory",
            format!("{} MB ({} MB in use)", r.mem_mb, r.used_mem_mb),
        ),
        ("Created", full(r.created_at)),
        ("Activated", format_time(r.activated_at)),
        ("Until", until(r, full)),
    ];
    if r.status == ReservationStatus::Pending {
        let mut waits: Vec<String> = r
            .blockers
            .iter()
            .map(|b| {
                let end = b.ends_by.map_or_else(
                    || "no walltime".to_owned(),
                    |t| format!("ends by {}", full(t)),
                );
                format!("{} ({end})", blocker(b))
            })
            .collect();
        if r.mem_shortfall_mb > 0 {
            waits.push(format!("{} of shared memory", mem_size(r.mem_shortfall_mb)));
        }
        rows.extend(
            waits
                .into_iter()
                .enumerate()
                .map(|(i, wait)| (if i == 0 { "Waiting for" } else { "" }, wait)),
        );
        rows.push(("Estimate", estimate(r, full)));
    }
    rows.iter()
        .map(|(label, value)| format!("{label:<12} : {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The owner, then the other members.
fn members(r: &ReservationResponse) -> String {
    std::iter::once(&r.owner)
        .chain(r.members.iter().filter(|m| **m != r.owner))
        .map(|m| shown(m))
        .collect::<Vec<_>>()
        .join(", ")
}

fn status_name(status: ReservationStatus) -> &'static str {
    match status {
        ReservationStatus::Pending => "pending",
        ReservationStatus::Active => "active",
    }
}

/// `job <id> (<user>): GPU 1, CPU 0-7`.
fn blocker(b: &BlockerResponse) -> String {
    let held: Vec<String> = [("GPU", &b.gpus), ("CPU", &b.cpus)]
        .into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(kind, ids)| format!("{kind} {}", id_ranges(ids)))
        .collect();
    let mut text = format!("job {} ({})", shown(&b.job_id), shown(&b.user));
    if !held.is_empty() {
        let _ = write!(text, ": {}", held.join(", "));
    }
    text
}

/// When a pending reservation should be ready, or why nobody can tell.
fn estimate(r: &ReservationResponse, time: impl Fn(Timestamp) -> String) -> String {
    if let Some(at) = r.ready_by {
        return format!("ready by {} at the latest", time(at));
    }
    match r.blockers.iter().find(|b| b.ends_by.is_none()) {
        Some(b) => format!("no estimate: job {} has no walltime", shown(&b.job_id)),
        None if r.mem_shortfall_mb > 0 => {
            "no estimate: a job using shared memory has no walltime".to_owned()
        }
        None => "no estimate".to_owned(),
    }
}

/// The end: a time, a length counted from activation, or `forever`.
fn until(r: &ReservationResponse, time: impl Fn(Timestamp) -> String) -> String {
    match (r.expires_at, r.duration_sec) {
        (Some(at), _) => time(at),
        (None, Some(sec)) => format!("{} after ready", duration(sec)),
        (None, None) => "forever".to_owned(),
    }
}

/// Memory in the units of the dashboard: `250G`, `1.5G`, or `512M` below a gigabyte.
fn mem_size(mb: u32) -> String {
    if mb.is_multiple_of(1024) {
        format!("{}G", mb / 1024)
    } else if mb >= 1024 {
        format!("{:.1}G", f64::from(mb) / 1024.0)
    } else {
        format!("{mb}M")
    }
}

/// Seconds as `3d`, `1d12h` or `1h30m`, the form `--for` takes, with `s` for spare seconds.
fn duration(sec: u32) -> String {
    let parts = [
        (sec / 86_400, 'd'),
        (sec % 86_400 / 3_600, 'h'),
        (sec % 3_600 / 60, 'm'),
        (sec % 60, 's'),
    ];
    let mut text = String::new();
    for (amount, unit) in parts.into_iter().filter(|(amount, _)| *amount > 0) {
        let _ = write!(text, "{amount}{unit}");
    }
    if text.is_empty() {
        "0s".to_owned()
    } else {
        text
    }
}

/// `time` rounded up to the minute, so that an upper bound stays one when the seconds are cut.
fn minute_up(time: Timestamp) -> Timestamp {
    let up = TimestampRound::new()
        .smallest(Unit::Minute)
        .mode(RoundMode::Ceil);
    time.round(up).unwrap_or(time)
}

/// `2026-12-12 09:00+00:00`: [`format_time`] with the seconds cut off.
fn format_minute(time: Timestamp) -> String {
    let dt = TimeZone::UTC.to_datetime(time);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}+00:00",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

/// `value`, or a dash when it is missing or empty.
fn or_dash(value: Option<&str>) -> &str {
    value.filter(|v| !v.is_empty()).unwrap_or(DASH)
}

fn usage_row(label: &str, total: u32, used: u32) -> String {
    let free = i64::from(total) - i64::from(used);
    format!("{label:<12}  {total:>10}  {used:>8}  {free:>8}")
}

/// `4` or `4 (IDs 0,1,2,3)`.
fn with_ids(count: u32, ids: &[u32]) -> String {
    if ids.is_empty() {
        count.to_string()
    } else {
        format!("{count} (IDs {})", id_list(ids))
    }
}

fn id_list(ids: &[u32]) -> String {
    if ids.is_empty() {
        return DASH.to_owned();
    }
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

/// Joins runs of consecutive IDs into ranges: `0-3,8`.
fn id_ranges(ids: &[u32]) -> String {
    if ids.is_empty() {
        return DASH.to_owned();
    }
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let range = |first: u32, last: u32| {
        if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        }
    };
    let mut parts = Vec::new();
    let (mut first, mut last) = (sorted[0], sorted[0]);
    for &id in &sorted[1..] {
        if id == last + 1 {
            last = id;
        } else {
            parts.push(range(first, last));
            (first, last) = (id, id);
        }
    }
    parts.push(range(first, last));
    parts.join(",")
}

fn numa_table(nodes: &[NumaNodeResponse]) -> Vec<String> {
    let rows: Vec<[String; 5]> = nodes
        .iter()
        .map(|n| {
            [
                n.id.to_string(),
                id_ranges(&n.cpus),
                n.free_cpus.to_string(),
                id_list(&n.gpus),
                id_list(&n.free_gpus),
            ]
        })
        .collect();
    let header = ["NUMA", "CPUS", "FREE CPUS", "GPUS", "FREE GPUS"].map(str::to_owned);
    let widths: [usize; 5] = std::array::from_fn(|i| {
        rows.iter()
            .map(|r| r[i].chars().count())
            .chain([header[i].chars().count()])
            .max()
            .unwrap_or(0)
    });
    let render = |row: &[String; 5]| {
        let cells: Vec<String> = row
            .iter()
            .zip(widths)
            .enumerate()
            .map(|(i, (cell, width))| {
                if i == 2 {
                    format!("{cell:>width$}")
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect();
        cells.join("  ").trim_end().to_owned()
    };
    let head = render(&header);
    let mut lines = vec![head.clone(), "-".repeat(head.chars().count())];
    lines.extend(rows.iter().map(render));
    lines
}

/// `2026-05-01 12:00:00+00:00`, with microseconds when there are any; a dash when missing.
fn format_time(time: Option<Timestamp>) -> String {
    let Some(time) = time else {
        return DASH.to_owned();
    };
    let dt = TimeZone::UTC.to_datetime(time);
    let mut text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    let micros = time.subsec_nanosecond() / 1000;
    if micros != 0 {
        let _ = write!(text, ".{micros:06}");
    }
    text.push_str("+00:00");
    text
}

#[cfg(test)]
mod tests {
    use qjob_api::reservation::{BlockerResponse, ReservationMode};
    use qjob_core::job::{FailReason, JobStatus};

    use super::*;

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn job(id: &str, user: &str, name: Option<&str>, status: JobStatus) -> JobResponse {
        JobResponse {
            id: id.to_owned(),
            user: user.to_owned(),
            name: name.map(str::to_owned),
            status,
            req_cpus: 4,
            req_gpus: 1,
            req_mem_mb: 16384,
            priority: 50,
            submitted_at: Some(ts("2026-05-01T12:00:00Z")),
            started_at: None,
            finished_at: None,
            exit_code: None,
            log_stdout: None,
            log_stderr: None,
            workdir: None,
            walltime_sec: None,
            assigned_cpus: vec![],
            assigned_gpus: vec![],
            fail_reason: None,
            peak_mem_mb: None,
            script_path: Some(format!("/home/{user}/job.sh")),
            reservation: None,
            wait_reason: None,
        }
    }

    fn three_jobs() -> Vec<JobResponse> {
        let mut running = job(
            "b2c3d4e5f6a1",
            "bob",
            Some("train-a-very-long-job-name"),
            JobStatus::Running,
        );
        running.req_gpus = 2;
        running.priority = 80;
        let mut failed = job("c3d4e5f6a1b2", "carol-longer-name", None, JobStatus::Failed);
        failed.req_cpus = 16;
        failed.req_gpus = 0;
        failed.priority = 5;
        vec![
            job("a1b2c3d4e5f6", "alice", Some("prep"), JobStatus::Queued),
            running,
            failed,
        ]
    }

    #[test]
    fn table_with_users() {
        insta::assert_snapshot!(job_table(&three_jobs(), true));
    }

    #[test]
    fn table_without_users() {
        insta::assert_snapshot!(job_table(&three_jobs(), false));
    }

    #[test]
    fn table_of_nothing_is_a_header() {
        let text = job_table(&[], true);
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn detail_of_a_running_job() {
        let mut j = job("b2c3d4e5f6a1", "bob", Some("train"), JobStatus::Running);
        j.started_at = Some("2026-05-01T12:01:02.250Z".parse().unwrap());
        j.walltime_sec = Some(7200);
        j.assigned_cpus = vec![0, 1, 2, 3];
        j.assigned_gpus = vec![2];
        j.script_path = Some("/home/bob/work/job.sh".into());
        j.workdir = Some("/home/bob/work".into());
        j.log_stdout = Some("/home/bob/work/job.sh.b2c3d4e5f6a1.stdout.log".into());
        j.log_stderr = Some("/home/bob/work/job.sh.b2c3d4e5f6a1.stderr.log".into());
        insta::assert_snapshot!(job_detail(&j));
    }

    #[test]
    fn detail_of_an_oom_failure() {
        let mut j = job("c3d4e5f6a1b2", "carol", None, JobStatus::Failed);
        j.started_at = Some(ts("2026-05-01T12:01:00Z"));
        j.finished_at = Some(ts("2026-05-01T12:09:30Z"));
        j.exit_code = Some(-9);
        j.fail_reason = Some(FailReason::Oom);
        j.peak_mem_mb = Some(32768);
        insta::assert_snapshot!(job_detail(&j));
    }

    #[test]
    fn detail_omits_rows_without_a_value() {
        let text = job_detail(&job("a1b2c3d4e5f6", "alice", None, JobStatus::Queued));
        for label in ["Walltime", "Fail reason", "Peak memory"] {
            assert!(!text.contains(label), "{label} in\n{text}");
        }
        assert!(text.contains("CPUs         : 4\n"));
    }

    #[test]
    fn timestamps_are_written_in_utc() {
        let text = job_detail(&job("a", "u", None, JobStatus::Queued));
        assert!(
            text.contains("Submitted    : 2026-05-01 12:00:00+00:00"),
            "{text}"
        );
    }

    #[test]
    fn empty_name_is_a_dash() {
        let text = job_detail(&job("a", "u", Some(""), JobStatus::Queued));
        assert!(text.contains("Name         : \u{2014}\n"), "{text}");
    }

    #[test]
    fn columns_stay_aligned_with_non_ascii_names_and_long_ids() {
        let jobs = [
            job(
                "0123456789abcdef0123",
                "z\u{f6}e",
                Some("tr\u{e4}in-\u{3b1}\u{3b2}"),
                JobStatus::Queued,
            ),
            job("b2c3d4e5f6a1", "bob", Some("plain"), JobStatus::Running),
        ];
        let text = job_table(&jobs, true);
        let lines: Vec<&str> = text.lines().collect();
        let column = lines[0].find("SCRIPT").unwrap();
        let scripts: Vec<String> = [lines[2], lines[3]]
            .iter()
            .map(|l| l.chars().skip(column).collect())
            .collect();
        assert_eq!(
            scripts,
            ["/home/z\u{f6}e/job.sh", "/home/bob/job.sh"],
            "{text}"
        );
        let widest = lines.iter().map(|l| l.chars().count()).max().unwrap();
        assert_eq!(lines[1].chars().count(), widest, "{text}");
        assert!(
            lines[2].starts_with("0123456789abcdef0123  z\u{f6}e"),
            "{text}"
        );
    }

    /// A job whose every text field carries an escape sequence and a line break.
    fn hostile_job() -> JobResponse {
        let odd = |text: &str| format!("{text}\u{1b}[31m\nforged");
        let mut j = job("a1b2c3d4e5f6", "bob", Some("n"), JobStatus::Running);
        j.id = odd("id");
        j.user = odd("user");
        j.name = Some(odd("name"));
        j.script_path = Some(odd("/s"));
        j.workdir = Some(odd("/w"));
        j.log_stdout = Some(odd("/o"));
        j.log_stderr = Some(odd("/e"));
        j
    }

    #[test]
    fn table_escapes_control_characters() {
        let text = job_table(&[hostile_job()], true);
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        let row = text.lines().nth(2).unwrap();
        for shown in [
            r"id\x1b[31m\x0aforged",
            r"user\x1b[31m\x0aforged",
            r"/s\x1b[31m\x0aforged",
        ] {
            assert!(row.contains(shown), "{shown} in {row}");
        }
        // The name is cut to its column after the escaping.
        assert!(row.contains(r"  name\x1b[31m\x0aforg  running"), "{row}");
    }

    #[test]
    fn detail_escapes_control_characters() {
        let plain = job_detail(&job("a", "u", Some("n"), JobStatus::Running));
        let text = job_detail(&hostile_job());
        assert_eq!(text.lines().count(), plain.lines().count(), "{text}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        for line in [
            r"ID           : id\x1b[31m\x0aforged",
            r"Name         : name\x1b[31m\x0aforged",
            r"User         : user\x1b[31m\x0aforged",
            r"Script       : /s\x1b[31m\x0aforged",
            r"Workdir      : /w\x1b[31m\x0aforged",
            r"Stdout log   : /o\x1b[31m\x0aforged",
            r"Stderr log   : /e\x1b[31m\x0aforged",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
        }
    }

    #[test]
    fn missing_script_is_a_dash() {
        let mut j = job("a", "u", None, JobStatus::Queued);
        j.script_path = None;
        assert!(job_table(&[j.clone()], true).ends_with("  \u{2014}"));
        assert!(job_detail(&j).contains("Script       : \u{2014}\n"));
    }

    fn resources() -> ResourceResponse {
        ResourceResponse {
            total_cpus: 32,
            total_gpus: 4,
            total_mem_mb: 131_072,
            max_walltime_sec: None,
            gpu_ids: vec![0, 1, 2, 3],
            used_cpus: 8,
            used_gpus: 2,
            used_mem_mb: 32768,
            free_gpu_ids: vec![0, 2, 3],
            max_contiguous_free_gpus: 2,
            enforce_mem: true,
            mem_enforced: true,
            numa_nodes: vec![],
            reservation_mode: ReservationMode::Admin,
            reservation_max_gpus: None,
            reservation_max_sec: None,
            shared: None,
        }
    }

    fn node(
        id: u32,
        cpus: Vec<u32>,
        idle_cpus: u32,
        gpus: Vec<u32>,
        idle: Vec<u32>,
    ) -> NumaNodeResponse {
        NumaNodeResponse {
            id,
            cpus,
            gpus,
            free_cpus: idle_cpus,
            free_gpus: idle,
        }
    }

    #[test]
    fn resources_one_node() {
        let mut res = resources();
        res.numa_nodes = vec![node(
            0,
            (0..32).collect(),
            24,
            vec![0, 1, 2, 3],
            vec![0, 2, 3],
        )];
        insta::assert_snapshot!(resources_view(&res));
    }

    #[test]
    fn resources_two_nodes() {
        let mut res = resources();
        res.numa_nodes = vec![
            node(0, (0..16).collect(), 10, vec![0, 1], vec![0]),
            node(1, (16..32).collect(), 14, vec![2, 3], vec![2, 3]),
        ];
        insta::assert_snapshot!(resources_view(&res));
    }

    #[test]
    fn resources_memory_limit_not_enforced() {
        let mut res = resources();
        res.mem_enforced = false;
        insta::assert_snapshot!(resources_view(&res));
    }

    #[test]
    fn memory_limit_off() {
        let mut res = resources();
        res.enforce_mem = false;
        res.mem_enforced = false;
        assert!(resources_view(&res).contains("Memory limit         off"));
    }

    #[test]
    fn ranges() {
        assert_eq!(id_ranges(&[0, 1, 2, 3, 8, 10, 11]), "0-3,8,10-11");
        assert_eq!(id_ranges(&[5]), "5");
        assert_eq!(id_ranges(&[]), DASH);
    }

    // Ports of tests/test_cli_resources.py::TestPrintResources.

    fn view_lines(res: &ResourceResponse) -> Vec<String> {
        resources_view(res).lines().map(str::to_owned).collect()
    }

    #[test]
    fn prints_free_gpu_ids_and_gpu_block() {
        let lines = view_lines(&resources());
        assert!(
            lines.contains(&"Free GPU IDs       0,2,3".to_owned()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(
                &"GPU block              2  (largest run of consecutive free GPU IDs)".to_owned()
            ),
            "{lines:#?}"
        );
    }

    #[test]
    fn free_gpu_lines_follow_the_gpu_ids_line() {
        let lines = view_lines(&resources());
        let at = lines.iter().position(|l| l.starts_with("GPU IDs")).unwrap();
        assert!(lines[at + 1].starts_with("Free GPU IDs"));
        assert!(lines[at + 2].starts_with("GPU block"));
    }

    #[test]
    fn no_free_gpu_ids_prints_dash_and_zero_block() {
        let mut res = resources();
        res.free_gpu_ids = vec![];
        res.max_contiguous_free_gpus = 0;
        let lines = view_lines(&res);
        assert!(
            lines.contains(&"Free GPU IDs           \u{2014}".to_owned()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(
                &"GPU block              0  (largest run of consecutive free GPU IDs)".to_owned()
            ),
            "{lines:#?}"
        );
    }

    /// A payload from a server without the free-GPU fields reads as empty and zero, so the
    /// view prints the dash and a block of 0 instead of leaving the lines out.
    #[test]
    fn older_server_payload_prints_the_defaults() {
        let res: ResourceResponse = serde_json::from_value(older_payload()).unwrap();
        let text = resources_view(&res);
        assert!(text.contains("Free GPU IDs           \u{2014}"), "{text}");
        assert!(text.contains("GPU IDs          0,1,2,3"), "{text}");
        assert!(text.contains("Memory(MB)"), "{text}");
    }

    // Ports of tests/test_cli_resources.py::TestParseResource.

    fn older_payload() -> serde_json::Value {
        serde_json::json!({
            "total_cpus": 32, "total_gpus": 4, "total_mem_mb": 131_072, "max_walltime_sec": null,
            "gpu_ids": [0, 1, 2, 3], "used_cpus": 8, "used_gpus": 2, "used_mem_mb": 32768,
        })
    }

    #[test]
    fn missing_keys_parse_as_defaults() {
        let res: ResourceResponse = serde_json::from_value(older_payload()).unwrap();
        assert_eq!(res.free_gpu_ids, Vec::<u32>::new());
        assert_eq!(res.max_contiguous_free_gpus, 0);
        assert_eq!(res.numa_nodes, vec![]);
    }

    #[test]
    fn present_keys_are_parsed() {
        let mut payload = older_payload();
        payload["free_gpu_ids"] = serde_json::json!([0, 2, 3]);
        payload["max_contiguous_free_gpus"] = serde_json::json!(2);
        let res: ResourceResponse = serde_json::from_value(payload).unwrap();
        assert_eq!(res.free_gpu_ids, [0, 2, 3]);
        assert_eq!(res.max_contiguous_free_gpus, 2);
    }

    #[test]
    fn empty_and_zero_are_read_as_given() {
        let mut payload = older_payload();
        payload["free_gpu_ids"] = serde_json::json!([]);
        payload["max_contiguous_free_gpus"] = serde_json::json!(0);
        let res: ResourceResponse = serde_json::from_value(payload).unwrap();
        assert_eq!(res.free_gpu_ids, Vec::<u32>::new());
        assert_eq!(res.max_contiguous_free_gpus, 0);
    }

    // Reservations

    fn reservations(list: Vec<ReservationResponse>) -> ReservationListResponse {
        ReservationListResponse {
            reservations: list,
            mode: ReservationMode::SelfService,
            max_gpus: None,
            max_sec: None,
        }
    }

    fn blocker(job_id: &str, user: &str, gpus: Vec<u32>, cpus: Vec<u32>) -> BlockerResponse {
        BlockerResponse {
            job_id: job_id.to_owned(),
            user: user.to_owned(),
            gpus,
            cpus,
            ends_by: None,
        }
    }

    /// araka's reservation of GPUs 2-3 until 12-12 18:00 in Tokyo, with one job running in it.
    fn active() -> ReservationResponse {
        ReservationResponse {
            name: "araka".into(),
            owner: "araka".into(),
            members: vec!["sato".into()],
            gpu_ids: vec![2, 3],
            cpu_ids: (24..48).collect(),
            mem_mb: 256_000,
            status: ReservationStatus::Active,
            created_at: ts("2026-12-05T01:00:00Z"),
            activated_at: Some(ts("2026-12-05T01:00:00.5Z")),
            expires_at: Some(ts("2026-12-12T09:00:00Z")),
            duration_sec: None,
            used_gpus: 1,
            used_cpus: 8,
            used_mem_mb: 16384,
            free_gpu_ids: vec![3],
            blockers: vec![],
            mem_shortfall_mb: 0,
            ready_by: None,
        }
    }

    /// tanaka's reservation of GPUs 0-1 for three days, held up by two jobs of other users.
    fn pending() -> ReservationResponse {
        let mut suzuki = blocker("3f2a91c0d4e7", "suzuki", vec![1], (0..8).collect());
        suzuki.ends_by = Some(ts("2026-12-06T05:00:00Z"));
        let mut kato = blocker("9b8c7d6e5f4a", "kato", vec![], vec![8, 9]);
        kato.ends_by = Some(ts("2026-12-06T02:30:00Z"));
        ReservationResponse {
            name: "tanaka".into(),
            owner: "tanaka".into(),
            members: vec![],
            gpu_ids: vec![0, 1],
            cpu_ids: (0..24).collect(),
            mem_mb: 256_000,
            status: ReservationStatus::Pending,
            activated_at: None,
            expires_at: None,
            duration_sec: Some(259_200),
            used_gpus: 0,
            used_cpus: 0,
            used_mem_mb: 0,
            free_gpu_ids: vec![0, 1],
            blockers: vec![suzuki, kato],
            ready_by: Some(ts("2026-12-06T05:00:00Z")),
            ..active()
        }
    }

    #[test]
    fn reservation_table_of_an_active_and_a_pending_one() {
        insta::assert_snapshot!(reservation_table(&reservations(vec![active(), pending()])));
    }

    /// A job without walltime holds a reserved GPU, so nothing tells when it ends.
    #[test]
    fn reservation_table_without_an_estimate() {
        let mut r = pending();
        r.name = "forever".into();
        r.duration_sec = None;
        r.blockers = vec![blocker("5e6f7a8b9c0d", "suzuki", vec![0], vec![])];
        r.ready_by = None;
        insta::assert_snapshot!(reservation_table(&reservations(vec![r])));
    }

    #[test]
    fn reservation_table_waiting_for_memory() {
        let mut r = pending();
        r.duration_sec = None;
        r.expires_at = Some(ts("2026-12-12T09:00:00Z"));
        r.blockers = vec![];
        r.mem_shortfall_mb = 32768;
        r.ready_by = Some(ts("2026-12-05T23:59:59Z"));
        insta::assert_snapshot!(reservation_table(&reservations(vec![r])));
    }

    #[test]
    fn reservation_table_of_nothing() {
        insta::assert_snapshot!(reservation_table(&reservations(vec![])));
    }

    /// A reservation whose every text field carries an escape sequence and a line break.
    fn hostile_reservation() -> ReservationResponse {
        let odd = |text: &str| format!("{text}\u{1b}[31m\nforged");
        let mut r = pending();
        r.name = odd("name");
        r.owner = odd("owner");
        r.members = vec![odd("member")];
        r.blockers = vec![blocker(&odd("job"), &odd("user"), vec![1], vec![])];
        r.ready_by = None;
        r
    }

    #[test]
    fn reservation_table_escapes_control_characters() {
        let text = reservation_table(&reservations(vec![hostile_reservation()]));
        assert!(!text.contains('\u{1b}'), "{text:?}");
        insta::assert_snapshot!(text);
    }

    #[test]
    fn reservation_detail_of_an_active_one() {
        insta::assert_snapshot!(reservation_detail(&active()));
    }

    #[test]
    fn reservation_detail_of_a_pending_one() {
        let mut r = pending();
        r.blockers[1].ends_by = None;
        r.mem_shortfall_mb = 1536;
        insta::assert_snapshot!(reservation_detail(&r));
    }

    #[test]
    fn reservation_detail_escapes_control_characters() {
        let text = reservation_detail(&hostile_reservation());
        assert!(!text.contains('\u{1b}'), "{text:?}");
        for line in [
            r"Name         : name\x1b[31m\x0aforged",
            r"Owner        : owner\x1b[31m\x0aforged",
            r"Members      : owner\x1b[31m\x0aforged, member\x1b[31m\x0aforged",
            r"Waiting for  : job job\x1b[31m\x0aforged (user\x1b[31m\x0aforged): GPU 1 (no walltime)",
            r"Estimate     : no estimate: job job\x1b[31m\x0aforged has no walltime",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
        }
    }

    #[test]
    fn an_owner_listed_among_the_members_is_shown_once() {
        let mut r = active();
        r.members = vec!["araka".into(), "sato".into()];
        assert!(
            reservation_detail(&r).contains("Members      : araka, sato\n"),
            "{}",
            reservation_detail(&r)
        );
    }

    #[test]
    fn memory_sizes() {
        assert_eq!(mem_size(256_000), "250G");
        assert_eq!(mem_size(1536), "1.5G");
        assert_eq!(mem_size(128_750), "125.7G");
        assert_eq!(mem_size(512), "512M");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(259_200), "3d");
        assert_eq!(duration(129_600), "1d12h");
        assert_eq!(duration(5_400), "1h30m");
        assert_eq!(duration(90_061), "1d1h1m1s");
        assert_eq!(duration(45), "45s");
    }
}
