//! Views of jobs, resources and reservations, drawn as boxed tables.
//!
//! Every function returns the text without a trailing newline. The text holds ANSI styles, so
//! it must be printed through `anstream`, which drops them when the output is not a terminal.
//! Times are written in the time zone of the [`Screen`], with the offset they have on their
//! own date, so that a time on the other side of a daylight-saving change gets its own offset.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::IsTerminal as _;

use anstyle::{AnsiColor, Style};
use jiff::tz::TimeZone;
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use qjob_api::job::JobResponse;
use qjob_api::reservation::{
    BlockerResponse, ReservationListResponse, ReservationMode, ReservationResponse,
    ReservationStatus, WaitReason,
};
use qjob_api::resource::{NumaNodeResponse, ResourceResponse};
use qjob_core::job::JobStatus;
use qjob_core::units::format_walltime;

use crate::grid::{Cell, Column, Grid, Overflow, cut_end};

/// Placeholder for a missing value.
const DASH: &str = "\u{2014}";
/// Longest job name shown in the table.
const NAME_WIDTH: usize = 20;
/// Cells of a usage bar.
const BAR_WIDTH: usize = 20;

/// The labels of `label │ value` views.
const LABEL: Style = Style::new().bold();
/// Missing values and explanations.
const MUTED: Style = AnsiColor::BrightBlack.on_default();
const GREEN: Style = AnsiColor::Green.on_default();
const YELLOW: Style = AnsiColor::Yellow.on_default();
const RED: Style = AnsiColor::Red.on_default();

/// Where a view is shown: the time zone its times are written in, and the width it should fit.
#[derive(Clone, Debug)]
pub struct Screen {
    /// The zone of the times, with its daylight-saving rules.
    pub tz: TimeZone,
    /// The width of the terminal; `None` when the output is no terminal, so nothing is cut.
    pub width: Option<usize>,
}

impl Screen {
    /// The host's time zone (from `TZ` or `/etc/localtime`) and, when stdout is a terminal,
    /// its width.
    #[must_use]
    pub fn detect() -> Self {
        let width = std::io::stdout()
            .is_terminal()
            .then(crossterm::terminal::size)
            .and_then(Result::ok)
            .map(|(columns, _)| usize::from(columns))
            .filter(|&columns| columns > 0);
        Self {
            tz: TimeZone::system(),
            width,
        }
    }
}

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

/// Lists jobs one per row.
///
/// `show_user` adds the `USER` column; a job in a reservation adds the `RSV` column. The script
/// path comes last; in a terminal too narrow for the table it loses its start, not its file
/// name.
#[must_use]
pub fn job_table(jobs: &[JobResponse], show_user: bool, screen: &Screen) -> String {
    let with_rsv = jobs.iter().any(|j| j.reservation.is_some());
    let mut columns = vec![Column::new("ID")];
    if show_user {
        columns.push(Column::new("USER"));
    }
    columns.extend([
        Column::new("NAME"),
        Column::new("STATUS"),
        Column::new("CPU").right(),
        Column::new("GPU").right(),
        Column::new("PRI").right(),
    ]);
    if with_rsv {
        columns.push(Column::new("RSV"));
    }
    columns.push(Column::new("SCRIPT").overflow(Overflow::CutStart));
    let mut grid = Grid::new(columns);
    for job in jobs {
        let mut cells: Vec<Cell> = vec![shown(&job.id).into_owned().into()];
        if show_user {
            cells.push(shown(&job.user).into_owned().into());
        }
        cells.extend([
            Cell::from(cut_end(
                &shown(job.name.as_deref().unwrap_or("")),
                NAME_WIDTH,
            )),
            job_status(job.status),
            job.req_cpus.to_string().into(),
            job.req_gpus.to_string().into(),
            job.priority.to_string().into(),
        ]);
        if with_rsv {
            cells.push(text_or_dash(job.reservation.as_deref()));
        }
        cells.push(text_or_dash(job.script_path.as_deref()));
        grid.row(cells);
    }
    grid.render(screen.width)
}

/// The state of a job, in its color.
fn job_status(status: JobStatus) -> Cell {
    let style = match status {
        JobStatus::Queued => YELLOW,
        JobStatus::Running => AnsiColor::Cyan.on_default().bold(),
        JobStatus::Cancelling => AnsiColor::Magenta.on_default(),
        JobStatus::Done => GREEN,
        JobStatus::Failed => RED.bold(),
        JobStatus::Cancelled => MUTED,
    };
    Cell::styled(status.as_str(), style)
}

/// Shows every field of one job as `label │ value` rows.
///
/// The reservation, why the job waits, walltime, the fail reason and the peak memory are left
/// out when the job has none; the assigned CPU and GPU IDs follow the requested counts.
#[must_use]
pub fn job_detail(job: &JobResponse, screen: &Screen) -> String {
    let time = |t: Option<Timestamp>| t.map_or_else(dash, |t| format_time(t, &screen.tz).into());
    let mut rows: Vec<(&str, Cell)> = vec![
        ("ID", shown(&job.id).into_owned().into()),
        ("Name", text_or_dash(job.name.as_deref())),
        ("User", shown(&job.user).into_owned().into()),
        ("Status", job_status(job.status)),
    ];
    if let Some(name) = &job.reservation {
        rows.push(("Reservation", shown(name).into_owned().into()));
    }
    if let Some(reason) = job.wait_reason {
        rows.push(("Waiting", Cell::styled(wait_text(reason), YELLOW)));
    }
    rows.extend([
        ("CPUs", with_ids(job.req_cpus, &job.assigned_cpus).into()),
        ("GPUs", with_ids(job.req_gpus, &job.assigned_gpus).into()),
        ("Memory", mem_size(job.req_mem_mb).into()),
    ]);
    if job.walltime_sec.is_some() {
        rows.push(("Walltime", format_walltime(job.walltime_sec).into()));
    }
    rows.extend([
        ("Priority", job.priority.to_string().into()),
        ("Submitted", time(job.submitted_at)),
        ("Started", time(job.started_at)),
        ("Finished", time(job.finished_at)),
        (
            "Exit code",
            match job.exit_code {
                None => dash(),
                Some(0) => Cell::styled("0", GREEN),
                Some(code) => Cell::styled(code.to_string(), RED),
            },
        ),
    ]);
    if let Some(reason) = job.fail_reason {
        rows.push(("Fail reason", Cell::styled(reason.as_str(), RED)));
    }
    if let Some(peak) = job.peak_mem_mb {
        rows.push(("Peak memory", mem_size(peak).into()));
    }
    rows.extend(
        [
            ("Script", &job.script_path),
            ("Workdir", &job.workdir),
            ("Stdout log", &job.log_stdout),
            ("Stderr log", &job.log_stderr),
        ]
        .map(|(label, value)| (label, text_or_dash(value.as_deref()))),
    );
    labelled(rows, screen)
}

/// `label │ value` rows in a box; a long value wraps.
fn labelled<'a>(rows: impl IntoIterator<Item = (&'a str, Cell)>, screen: &Screen) -> String {
    let mut grid = Grid::headless(vec![
        Column::new(""),
        Column::new("").overflow(Overflow::Wrap),
    ]);
    for (label, value) in rows {
        grid.row([Cell::styled(label, LABEL), value]);
    }
    grid.render(screen.width)
}

/// Shows totals, usage and free capacity with a bar, then the GPUs and the settings, then the
/// shared pool and each reservation when there are any, then a per-node table when there are
/// several NUMA nodes; each in its own box.
#[must_use]
pub fn resources_view(
    res: &ResourceResponse,
    reservations: &[ReservationResponse],
    screen: &Screen,
) -> String {
    let mut usage = Grid::new(vec![
        Column::new("RESOURCE"),
        Column::new("TOTAL").right(),
        Column::new("USED").right(),
        Column::new("FREE").right(),
        Column::new("USAGE"),
    ]);
    for (label, total, used) in [
        ("CPUs", res.total_cpus, res.used_cpus),
        ("GPUs", res.total_gpus, res.used_gpus),
    ] {
        let free = i64::from(total) - i64::from(used);
        usage.row([
            Cell::styled(label, LABEL),
            total.to_string().into(),
            used.to_string().into(),
            free.to_string().into(),
            usage_bar(used, total),
        ]);
    }
    let free_mem = if res.used_mem_mb > res.total_mem_mb {
        format!("-{}", mem_size(res.used_mem_mb - res.total_mem_mb))
    } else {
        mem_size(res.total_mem_mb - res.used_mem_mb)
    };
    usage.row([
        Cell::styled("Memory", LABEL),
        mem_size(res.total_mem_mb).into(),
        mem_size(res.used_mem_mb).into(),
        free_mem.into(),
        usage_bar(res.used_mem_mb, res.total_mem_mb),
    ]);

    let mut settings: Vec<(&str, Cell)> = Vec::new();
    if !res.gpu_ids.is_empty() {
        settings.push(("GPU IDs", id_list(&res.gpu_ids)));
    }
    settings.push(("Free GPU IDs", id_list(&res.free_gpu_ids)));
    settings.push((
        "GPU block",
        format!(
            "{} (largest run of consecutive free GPU IDs)",
            res.max_contiguous_free_gpus
        )
        .into(),
    ));
    let limit = match (res.enforce_mem, res.mem_enforced) {
        (false, _) => Cell::styled("off", MUTED),
        (true, true) => Cell::styled("on", GREEN),
        (true, false) => Cell::styled("on (not enforced: memory cgroup unavailable)", YELLOW),
    };
    settings.push(("Memory limit", limit));
    settings.push((
        "Walltime",
        res.max_walltime_sec
            .map_or_else(dash, |sec| format_walltime(Some(sec)).into()),
    ));
    let reserving = match res.reservation_mode {
        ReservationMode::Admin => "admin only".to_owned(),
        ReservationMode::SelfService => format!(
            "self-service ({})",
            limits(res.reservation_max_gpus, res.reservation_max_sec, "")
        ),
    };
    settings.push(("Reservations", reserving.into()));

    let mut boxes = vec![usage.render(screen.width), labelled(settings, screen)];
    if !reservations.is_empty() {
        boxes.push(scope_grid(res, reservations).render(screen.width));
    }
    if res.numa_nodes.len() >= 2 {
        boxes.push(numa_grid(&res.numa_nodes).render(screen.width));
    }
    boxes.join("\n\n")
}

/// A bar of [`BAR_WIDTH`] cells and the percentage, green, then yellow from 80% and red from
/// 95%; a dash when there is nothing to measure.
fn usage_bar(used: u32, total: u32) -> Cell {
    if total == 0 {
        return dash();
    }
    let ratio = f64::from(used) / f64::from(total);
    let cells = u64::from(used) * BAR_WIDTH as u64 / u64::from(total);
    let filled = usize::try_from(cells).map_or(BAR_WIDTH, |c| c.min(BAR_WIDTH));
    let style = if ratio < 0.8 {
        GREEN
    } else if ratio < 0.95 {
        YELLOW
    } else {
        RED
    };
    Cell::styled(
        format!(
            "{}{} {:>3.0}%",
            "█".repeat(filled),
            "░".repeat(BAR_WIDTH - filled),
            ratio * 100.0
        ),
        style,
    )
}

/// Lists reservations one per row, or says there are none; then who may reserve, and how much.
///
/// Below a pending reservation come the jobs that hold it up, the memory it waits for and when
/// it should be ready.
#[must_use]
pub fn reservation_table(list: &ReservationListResponse, screen: &Screen) -> String {
    let table = if list.reservations.is_empty() {
        "No reservations.".to_owned()
    } else {
        listed(&list.reservations, screen)
    };
    let mode = match list.mode {
        ReservationMode::Admin => "admin (only administrators change reservations)".to_owned(),
        ReservationMode::SelfService => format!(
            "self ({})",
            limits(list.max_gpus, list.max_sec, " per reservation")
        ),
    };
    format!("{table}\n\n{LABEL}Mode:{LABEL:#} {mode}")
}

/// `at most 2 GPUs, at most 7d` followed by `per`, or `no limits`.
fn limits(max_gpus: Option<u32>, max_sec: Option<u32>, per: &str) -> String {
    let each: Vec<String> = [
        max_gpus.map(|n| format!("at most {n} GPU{}", if n == 1 { "" } else { "s" })),
        max_sec.map(|sec| format!("at most {}", duration(sec))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if each.is_empty() {
        "no limits".to_owned()
    } else {
        format!("{}{per}", each.join(", "))
    }
}

/// The reservations one per row, with what the pending ones wait for below them, set apart by
/// lines.
fn listed(reservations: &[ReservationResponse], screen: &Screen) -> String {
    let mut grid = Grid::new(vec![
        Column::new("NAME"),
        Column::new("OWNER"),
        Column::new("MEMBERS").overflow(Overflow::Wrap),
        Column::new("STATE"),
        Column::new("GPUS"),
        Column::new("CPUS"),
        Column::new("MEM").right(),
        Column::new("UNTIL"),
    ]);
    let mut had_notes = false;
    for (at, r) in reservations.iter().enumerate() {
        let mut notes = Vec::new();
        if r.status == ReservationStatus::Pending {
            notes.extend(
                r.blockers
                    .iter()
                    .map(|b| format!("waiting for {}", blocker(b))),
            );
            if r.mem_shortfall_mb > 0 {
                notes.push(format!(
                    "waiting for {} of shared memory",
                    mem_size(r.mem_shortfall_mb)
                ));
            }
            notes.push(estimate(r, |t| upper_bound_minute(t, &screen.tz)));
        }
        if at > 0 && (had_notes || !notes.is_empty()) {
            grid.rule();
        }
        grid.row([
            Cell::styled(shown(&r.name).into_owned(), LABEL),
            shown(&r.owner).into_owned().into(),
            members(r).into(),
            reservation_status(r.status),
            id_ranges(&r.gpu_ids).into(),
            id_ranges(&r.cpu_ids).into(),
            mem_size(r.mem_mb).into(),
            until(r, |t| format_minute(t, &screen.tz)).into(),
        ]);
        had_notes = !notes.is_empty();
        for note in notes {
            grid.note(Cell::styled(format!("  ↳ {note}"), MUTED));
        }
    }
    grid.render(screen.width)
}

/// The state of a reservation, in its color.
fn reservation_status(status: ReservationStatus) -> Cell {
    let style = match status {
        ReservationStatus::Pending => YELLOW,
        ReservationStatus::Active => GREEN,
    };
    Cell::styled(status_name(status), style)
}

/// Shows one reservation as `label │ value` rows; a pending one adds what it waits for.
#[must_use]
pub fn reservation_detail(r: &ReservationResponse, screen: &Screen) -> String {
    let full = |time| format_time(time, &screen.tz);
    let upper = |time| format_time(second_up(time), &screen.tz);
    let mut rows: Vec<(&str, Cell)> = vec![
        ("Name", shown(&r.name).into_owned().into()),
        ("Owner", shown(&r.owner).into_owned().into()),
        ("Members", members(r).into()),
        ("Status", reservation_status(r.status)),
        (
            "GPUs",
            format!(
                "{} ({} in use, free: {})",
                id_ranges(&r.gpu_ids),
                r.used_gpus,
                id_ranges(&r.free_gpu_ids)
            )
            .into(),
        ),
        (
            "CPUs",
            format!("{} ({} in use)", id_ranges(&r.cpu_ids), r.used_cpus).into(),
        ),
        (
            "Memory",
            format!(
                "{} ({} in use)",
                mem_size(r.mem_mb),
                mem_size(r.used_mem_mb)
            )
            .into(),
        ),
        ("Created", full(r.created_at).into()),
        (
            "Activated",
            r.activated_at.map_or_else(dash, |t| full(t).into()),
        ),
        ("Until", until(r, full).into()),
    ];
    if r.status == ReservationStatus::Pending {
        let mut waits: Vec<String> = r
            .blockers
            .iter()
            .map(|b| {
                let end = b.ends_by.map_or_else(
                    || "no walltime".to_owned(),
                    |t| format!("ends by {}", upper(t)),
                );
                format!("{} ({end})", blocker(b))
            })
            .collect();
        if r.mem_shortfall_mb > 0 {
            waits.push(format!("{} of shared memory", mem_size(r.mem_shortfall_mb)));
        }
        rows.extend(waits.into_iter().enumerate().map(|(i, wait)| {
            (
                if i == 0 { "Waiting for" } else { "" },
                Cell::styled(wait, YELLOW),
            )
        }));
        rows.push(("Estimate", estimate(r, upper).into()));
    }
    labelled(rows, screen)
}

/// `Reservation: <name>` for a job in a reservation.
///
/// While the job waits for its reservation to activate, `reservation` is that reservation, read
/// after the job: still pending, it adds when it should be ready; `None` (not read) adds only
/// that it is pending; active by now, it adds nothing.
#[must_use]
pub fn reservation_line(
    job: &JobResponse,
    reservation: Option<&ReservationResponse>,
    tz: &TimeZone,
) -> Option<String> {
    let mut line = format!("Reservation: {}", shown(job.reservation.as_deref()?));
    if job.wait_reason == Some(WaitReason::ReservationPending) {
        match reservation {
            Some(r) if r.status == ReservationStatus::Active => {}
            Some(r) => {
                let ready = estimate(r, |t| upper_bound_minute(t, tz));
                let _ = write!(line, " (pending, {ready})");
            }
            None => line.push_str(" (pending)"),
        }
    }
    Some(line)
}

/// Why a queued job does not run.
fn wait_text(reason: WaitReason) -> &'static str {
    match reason {
        WaitReason::ReservationPending => "reservation is pending",
        WaitReason::ExceedsReservation => "does not fit the reservation",
        WaitReason::ExceedsShared => "does not fit the shared pool",
    }
}

/// The shared pool, when the server reports it, and each reservation: IDs, memory and usage.
///
/// The pool's CPUs are the managed ones, `0..total_cpus`, that no reservation holds.
fn scope_grid(res: &ResourceResponse, reservations: &[ReservationResponse]) -> Grid {
    let mut grid = Grid::new(vec![
        Column::new("SCOPE"),
        Column::new("GPUS"),
        Column::new("CPUS"),
        Column::new("MEM").right(),
        Column::new("USED"),
    ]);
    if let Some(pool) = &res.shared {
        let reserved: BTreeSet<u32> = reservations
            .iter()
            .flat_map(|r| r.cpu_ids.iter().copied())
            .collect();
        let cpus: Vec<u32> = (0..res.total_cpus)
            .filter(|cpu| !reserved.contains(cpu))
            .collect();
        grid.row([
            Cell::styled("shared", LABEL),
            id_ranges(&pool.gpu_ids).into(),
            id_ranges(&cpus).into(),
            mem_size(pool.mem_mb).into(),
            usage(
                [pool.used_gpus, pool.used_cpus, pool.used_mem_mb],
                [count(&pool.gpu_ids), pool.cpus, pool.mem_mb],
            )
            .into(),
        ]);
    }
    for r in reservations {
        grid.row([
            Cell::styled(shown(&r.name).into_owned(), LABEL),
            id_ranges(&r.gpu_ids).into(),
            id_ranges(&r.cpu_ids).into(),
            mem_size(r.mem_mb).into(),
            usage(
                [r.used_gpus, r.used_cpus, r.used_mem_mb],
                [count(&r.gpu_ids), count(&r.cpu_ids), r.mem_mb],
            )
            .into(),
        ]);
    }
    grid
}

/// What running jobs hold of a scope's GPUs, CPUs and memory: `GPU 1/2, CPU 4/24, 16G/250G`.
fn usage(held: [u32; 3], size: [u32; 3]) -> String {
    format!(
        "GPU {}/{}, CPU {}/{}, {}/{}",
        held[0],
        size[0],
        held[1],
        size[1],
        mem_size(held[2]),
        mem_size(size[2])
    )
}

fn count(ids: &[u32]) -> u32 {
    u32::try_from(ids.len()).unwrap_or(u32::MAX)
}

/// The owner, then the other members.
pub fn members(r: &ReservationResponse) -> String {
    std::iter::once(&r.owner)
        .chain(r.members.iter().filter(|m| **m != r.owner))
        .map(|m| shown(m))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `pending` or `active`.
pub fn status_name(status: ReservationStatus) -> &'static str {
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
pub fn until(r: &ReservationResponse, time: impl Fn(Timestamp) -> String) -> String {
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

/// `time` rounded up to `unit`, so that an upper bound stays one when the rest is cut.
fn round_up(time: Timestamp, unit: Unit) -> Timestamp {
    let up = TimestampRound::new().smallest(unit).mode(RoundMode::Ceil);
    time.round(up).unwrap_or(time)
}

/// `time` rounded up to the second.
fn second_up(time: Timestamp) -> Timestamp {
    round_up(time, Unit::Second)
}

/// An upper bound to the minute: [`format_minute`] of `time` rounded up.
pub fn upper_bound_minute(time: Timestamp, tz: &TimeZone) -> String {
    format_minute(round_up(time, Unit::Minute), tz)
}

/// `2026-12-12 18:00+09:00`: [`format_time`] with the seconds cut off.
pub fn format_minute(time: Timestamp, tz: &TimeZone) -> String {
    time.to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%d %H:%M%:z")
        .to_string()
}

/// `2026-05-01 21:00:00+09:00`: `time` in `tz` with the offset `tz` has at that time, which in
/// summer is the daylight-saving one; the fraction of a second is cut off.
pub fn format_time(time: Timestamp, tz: &TimeZone) -> String {
    time.to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%d %H:%M:%S%:z")
        .to_string()
}

/// A muted dash, for a missing value.
fn dash() -> Cell {
    Cell::styled(DASH, MUTED)
}

/// `value` shown safely, or a dash when it is missing or empty.
fn text_or_dash(value: Option<&str>) -> Cell {
    match value.filter(|v| !v.is_empty()) {
        Some(value) => shown(value).into_owned().into(),
        None => dash(),
    }
}

/// `4` or `4 (IDs 0-3)`.
fn with_ids(count: u32, ids: &[u32]) -> String {
    if ids.is_empty() {
        count.to_string()
    } else {
        format!("{count} (IDs {})", id_ranges(ids))
    }
}

fn id_list(ids: &[u32]) -> Cell {
    if ids.is_empty() {
        return dash();
    }
    ids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
        .into()
}

/// Joins runs of consecutive IDs into ranges: `0-3,8`.
pub fn id_ranges(ids: &[u32]) -> String {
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

fn numa_grid(nodes: &[NumaNodeResponse]) -> Grid {
    let mut grid = Grid::new(vec![
        Column::new("NUMA").right(),
        Column::new("CPUS"),
        Column::new("FREE CPUS").right(),
        Column::new("GPUS"),
        Column::new("FREE GPUS"),
    ]);
    for n in nodes {
        grid.row([
            Cell::styled(n.id.to_string(), LABEL),
            id_ranges(&n.cpus).into(),
            n.free_cpus.to_string().into(),
            id_list(&n.gpus),
            id_list(&n.free_gpus),
        ]);
    }
    grid
}

#[cfg(test)]
mod tests {
    use qjob_api::reservation::{BlockerResponse, SharedPoolResponse};
    use qjob_core::job::{FailReason, JobStatus};

    use super::*;
    use crate::grid::plain;

    /// The screen of the tests: times in UTC, nothing cut to a terminal's width.
    fn utc() -> Screen {
        Screen {
            tz: TimeZone::UTC,
            width: None,
        }
    }

    // The views as they print where colors are off, on the screen of the tests.

    fn job_table(jobs: &[JobResponse], show_user: bool) -> String {
        plain(&super::job_table(jobs, show_user, &utc()))
    }

    fn job_detail(job: &JobResponse) -> String {
        plain(&super::job_detail(job, &utc()))
    }

    fn resources_view(res: &ResourceResponse, reservations: &[ReservationResponse]) -> String {
        plain(&super::resources_view(res, reservations, &utc()))
    }

    fn reservation_table(list: &ReservationListResponse) -> String {
        plain(&super::reservation_table(list, &utc()))
    }

    fn reservation_detail(r: &ReservationResponse) -> String {
        plain(&super::reservation_detail(r, &utc()))
    }

    fn reservation_line(job: &JobResponse, r: Option<&ReservationResponse>) -> Option<String> {
        super::reservation_line(job, r, &TimeZone::UTC)
    }

    /// The cells of one row of a box, trimmed; a border line is one cell.
    fn cells(line: &str) -> Vec<&str> {
        line.trim_start_matches('│')
            .trim_end_matches('│')
            .split('│')
            .map(str::trim)
            .collect()
    }

    /// The rows of the box that begins at the line starting with `head`, title row included.
    fn rows_from<'a>(text: &'a str, head: &str) -> Vec<Vec<&'a str>> {
        text.lines()
            .skip_while(|l| !l.starts_with(head))
            .take_while(|l| !l.starts_with('╰'))
            .filter(|l| l.starts_with('│'))
            .map(cells)
            .collect()
    }

    /// The value of the row labelled `label` in a `label │ value` view.
    fn value(text: &str, label: &str) -> String {
        text.lines()
            .map(cells)
            .find(|c| c.first() == Some(&label) && c.len() > 1)
            .map_or_else(|| panic!("no {label} row in\n{text}"), |c| c[1].to_owned())
    }

    /// The labels of the rows of a `label │ value` view, top to bottom.
    fn labels(text: &str) -> Vec<String> {
        text.lines()
            .filter(|l| l.starts_with('│'))
            .map(|l| cells(l)[0].to_owned())
            .collect()
    }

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
        assert_eq!(text.lines().count(), 3, "{text}");
        assert_eq!(
            cells(text.lines().nth(1).unwrap()),
            [
                "ID", "USER", "NAME", "STATUS", "CPU", "GPU", "PRI", "SCRIPT"
            ]
        );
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
        assert_eq!(value(&text, "CPUs"), "4");
    }

    #[test]
    fn timestamps_are_written_in_the_zone_of_the_screen() {
        let job = job("a", "u", None, JobStatus::Queued);
        assert_eq!(
            value(&job_detail(&job), "Submitted"),
            "2026-05-01 12:00:00+00:00"
        );
        let tokyo = Screen {
            tz: TimeZone::posix("JST-9").unwrap(),
            width: None,
        };
        let text = plain(&super::job_detail(&job, &tokyo));
        assert_eq!(value(&text, "Submitted"), "2026-05-01 21:00:00+09:00");
    }

    /// New York's rules: EST, five hours behind UTC, and EDT, four hours behind, from the
    /// second Sunday of March at 2:00 to the first Sunday of November at 2:00.
    fn new_york() -> TimeZone {
        TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
    }

    #[test]
    fn each_time_gets_the_offset_of_its_own_date() {
        let tz = new_york();
        let at = |text: &str| format_time(ts(text), &tz);
        assert_eq!(at("2026-01-15T12:00:00Z"), "2026-01-15 07:00:00-05:00");
        assert_eq!(at("2026-07-15T12:00:00Z"), "2026-07-15 08:00:00-04:00");
        // Clocks jump from 2:00 to 3:00 on 8 March 2026, and fall back from 2:00 to 1:00 on
        // 1 November.
        assert_eq!(at("2026-03-08T06:59:59Z"), "2026-03-08 01:59:59-05:00");
        assert_eq!(at("2026-03-08T07:00:00Z"), "2026-03-08 03:00:00-04:00");
        assert_eq!(at("2026-11-01T05:30:00Z"), "2026-11-01 01:30:00-04:00");
        assert_eq!(at("2026-11-01T06:30:00Z"), "2026-11-01 01:30:00-05:00");
        assert_eq!(
            format_minute(ts("2026-07-15T12:00:59Z"), &tz),
            "2026-07-15 08:00-04:00"
        );
        assert_eq!(
            upper_bound_minute(ts("2026-03-08T06:59:30Z"), &tz),
            "2026-03-08 03:00-04:00"
        );
    }

    #[test]
    fn the_fraction_of_a_second_is_cut() {
        let time = ts("2026-05-01T12:01:02.750Z");
        assert_eq!(
            format_time(time, &TimeZone::UTC),
            "2026-05-01 12:01:02+00:00"
        );
        assert_eq!(
            format_time(second_up(time), &TimeZone::UTC),
            "2026-05-01 12:01:03+00:00"
        );
    }

    #[test]
    fn reservations_list_their_ends_in_the_zone_of_the_screen() {
        let mut winter = active();
        winter.name = "winter".into();
        winter.expires_at = Some(ts("2026-12-12T14:00:00Z"));
        let mut summer = active();
        summer.name = "summer".into();
        summer.expires_at = Some(ts("2026-07-12T13:00:00Z"));
        let screen = Screen {
            tz: new_york(),
            width: None,
        };
        let text = plain(&super::reservation_table(
            &reservations(vec![winter, summer]),
            &screen,
        ));
        let rows = rows_from(&text, "╭");
        assert_eq!(rows[1][7], "2026-12-12 09:00-05:00", "{text}");
        assert_eq!(rows[2][7], "2026-07-12 09:00-04:00", "{text}");
    }

    #[test]
    fn empty_name_is_a_dash() {
        let text = job_detail(&job("a", "u", Some(""), JobStatus::Queued));
        assert_eq!(value(&text, "Name"), "\u{2014}", "{text}");
    }

    #[test]
    fn columns_stay_aligned_with_non_ascii_names_and_long_ids() {
        use unicode_width::UnicodeWidthStr as _;
        let jobs = [
            job(
                "0123456789abcdef0123",
                "z\u{f6}e",
                Some("tr\u{e4}in-\u{3b1}\u{3b2}"),
                JobStatus::Queued,
            ),
            job(
                "b2c3d4e5f6a1",
                "bob",
                Some("学習ジョブ"),
                JobStatus::Running,
            ),
        ];
        let text = job_table(&jobs, true);
        let widths: Vec<usize> = text.lines().map(str::width).collect();
        assert!(widths.iter().all(|&w| w == widths[0]), "{text}");
        let rows = rows_from(&text, "╭");
        assert_eq!(
            rows[1][..3],
            [
                "0123456789abcdef0123",
                "z\u{f6}e",
                "tr\u{e4}in-\u{3b1}\u{3b2}"
            ],
            "{text}"
        );
        assert_eq!(rows[1].last(), Some(&"/home/z\u{f6}e/job.sh"), "{text}");
        assert_eq!(rows[2][2], "学習ジョブ", "{text}");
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
        assert_eq!(text.lines().count(), 5, "{text}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        let row = &rows_from(&text, "╭")[1];
        assert_eq!(row[0], r"id\x1b[31m\x0aforged");
        assert_eq!(row[1], r"user\x1b[31m\x0aforged");
        assert_eq!(row[row.len() - 1], r"/s\x1b[31m\x0aforged");
        // The name is cut to its column after the escaping.
        assert_eq!(row[2], "name\\x1b[31m\\x0afor\u{2026}");
    }

    #[test]
    fn detail_escapes_control_characters() {
        let plain_detail = job_detail(&job("a", "u", Some("n"), JobStatus::Running));
        let text = job_detail(&hostile_job());
        assert_eq!(text.lines().count(), plain_detail.lines().count(), "{text}");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        for (label, shown) in [
            ("ID", r"id\x1b[31m\x0aforged"),
            ("Name", r"name\x1b[31m\x0aforged"),
            ("User", r"user\x1b[31m\x0aforged"),
            ("Script", r"/s\x1b[31m\x0aforged"),
            ("Workdir", r"/w\x1b[31m\x0aforged"),
            ("Stdout log", r"/o\x1b[31m\x0aforged"),
            ("Stderr log", r"/e\x1b[31m\x0aforged"),
        ] {
            assert_eq!(value(&text, label), shown, "{text}");
        }
    }

    #[test]
    fn missing_script_is_a_dash() {
        let mut j = job("a", "u", None, JobStatus::Queued);
        j.script_path = None;
        let table = job_table(&[j.clone()], true);
        assert_eq!(rows_from(&table, "╭")[1].last(), Some(&"\u{2014}"));
        assert_eq!(value(&job_detail(&j), "Script"), "\u{2014}");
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
        insta::assert_snapshot!(resources_view(&res, &[]));
    }

    #[test]
    fn resources_two_nodes() {
        let mut res = resources();
        res.numa_nodes = vec![
            node(0, (0..16).collect(), 10, vec![0, 1], vec![0]),
            node(1, (16..32).collect(), 14, vec![2, 3], vec![2, 3]),
        ];
        insta::assert_snapshot!(resources_view(&res, &[]));
    }

    #[test]
    fn resources_memory_limit_not_enforced() {
        let mut res = resources();
        res.mem_enforced = false;
        insta::assert_snapshot!(resources_view(&res, &[]));
    }

    /// Users see whether they may reserve even when nobody has; an older server, which does not
    /// send the settings, reads as `admin` mode.
    #[test]
    fn the_reservation_row_is_always_shown() {
        let row = |reservation_mode, reservation_max_gpus, reservation_max_sec| {
            let res = ResourceResponse {
                reservation_mode,
                reservation_max_gpus,
                reservation_max_sec,
                ..resources()
            };
            let text = resources_view(&res, &[]);
            assert_eq!(labels(&text).last().unwrap(), "Reservations", "{text}");
            value(&text, "Reservations")
        };
        assert_eq!(row(ReservationMode::Admin, Some(2), None), "admin only");
        assert_eq!(
            row(ReservationMode::SelfService, None, None),
            "self-service (no limits)"
        );
        assert_eq!(
            row(ReservationMode::SelfService, Some(2), Some(604_800)),
            "self-service (at most 2 GPUs, at most 7d)"
        );
        let res: ResourceResponse = serde_json::from_value(older_payload()).unwrap();
        assert_eq!(
            value(&resources_view(&res, &[]), "Reservations"),
            "admin only"
        );
    }

    #[test]
    fn memory_limit_off() {
        let mut res = resources();
        res.enforce_mem = false;
        res.mem_enforced = false;
        assert_eq!(value(&resources_view(&res, &[]), "Memory limit"), "off");
    }

    #[test]
    fn ranges() {
        assert_eq!(id_ranges(&[0, 1, 2, 3, 8, 10, 11]), "0-3,8,10-11");
        assert_eq!(id_ranges(&[5]), "5");
        assert_eq!(id_ranges(&[]), DASH);
    }

    // Ports of tests/test_cli_resources.py::TestPrintResources.

    fn view(res: &ResourceResponse) -> String {
        resources_view(res, &[])
    }

    #[test]
    fn prints_free_gpu_ids_and_gpu_block() {
        let text = view(&resources());
        assert_eq!(value(&text, "Free GPU IDs"), "0,2,3");
        assert_eq!(
            value(&text, "GPU block"),
            "2 (largest run of consecutive free GPU IDs)"
        );
    }

    #[test]
    fn free_gpu_lines_follow_the_gpu_ids_line() {
        let labels = labels(&view(&resources()));
        let at = labels.iter().position(|l| l == "GPU IDs").unwrap();
        assert_eq!(labels[at + 1], "Free GPU IDs");
        assert_eq!(labels[at + 2], "GPU block");
    }

    #[test]
    fn no_free_gpu_ids_prints_dash_and_zero_block() {
        let mut res = resources();
        res.free_gpu_ids = vec![];
        res.max_contiguous_free_gpus = 0;
        let text = view(&res);
        assert_eq!(value(&text, "Free GPU IDs"), "\u{2014}");
        assert_eq!(
            value(&text, "GPU block"),
            "0 (largest run of consecutive free GPU IDs)"
        );
    }

    /// A payload from a server without the free-GPU fields reads as empty and zero, so the
    /// view prints the dash and a block of 0 instead of leaving the lines out.
    #[test]
    fn older_server_payload_prints_the_defaults() {
        let res: ResourceResponse = serde_json::from_value(older_payload()).unwrap();
        let text = resources_view(&res, &[]);
        assert_eq!(value(&text, "Free GPU IDs"), "\u{2014}");
        assert_eq!(value(&text, "GPU IDs"), "0,1,2,3");
        assert_eq!(value(&text, "Memory"), "128G");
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

    /// Who may reserve, and how much, closes the list, also an empty one.
    #[test]
    fn the_list_ends_with_the_mode_and_its_limits() {
        let last_line = |mode, max_gpus, max_sec| {
            let list = ReservationListResponse {
                reservations: vec![],
                mode,
                max_gpus,
                max_sec,
            };
            reservation_table(&list).lines().last().unwrap().to_owned()
        };
        let admin = "Mode: admin (only administrators change reservations)";
        assert_eq!(last_line(ReservationMode::Admin, None, None), admin);
        // The limits bind users of `self` mode only.
        assert_eq!(
            last_line(ReservationMode::Admin, Some(2), Some(3600)),
            admin
        );
        for (max_gpus, max_sec, line) in [
            (None, None, "Mode: self (no limits)"),
            (
                Some(2),
                Some(604_800),
                "Mode: self (at most 2 GPUs, at most 7d per reservation)",
            ),
            (Some(1), None, "Mode: self (at most 1 GPU per reservation)"),
            (
                None,
                Some(129_600),
                "Mode: self (at most 1d12h per reservation)",
            ),
        ] {
            assert_eq!(
                last_line(ReservationMode::SelfService, max_gpus, max_sec),
                line
            );
        }
        let text = reservation_table(&reservations(vec![active()]));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[lines.len() - 2..],
            ["", "Mode: self (no limits)"],
            "{text}"
        );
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
        for (label, shown) in [
            ("Name", r"name\x1b[31m\x0aforged"),
            ("Owner", r"owner\x1b[31m\x0aforged"),
            (
                "Members",
                r"owner\x1b[31m\x0aforged, member\x1b[31m\x0aforged",
            ),
            (
                "Waiting for",
                r"job job\x1b[31m\x0aforged (user\x1b[31m\x0aforged): GPU 1 (no walltime)",
            ),
            (
                "Estimate",
                r"no estimate: job job\x1b[31m\x0aforged has no walltime",
            ),
        ] {
            assert_eq!(value(&text, label), shown, "{text}");
        }
    }

    #[test]
    fn an_owner_listed_among_the_members_is_shown_once() {
        let mut r = active();
        r.members = vec!["araka".into(), "sato".into()];
        assert_eq!(value(&reservation_detail(&r), "Members"), "araka, sato");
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

    // Reservations in the job and resource views

    /// The host of the design's example: two NUMA nodes of 48 CPUs and 4 GPUs, 1000G of memory,
    /// with araka's reservation of GPUs 2-3 and tanaka's of GPUs 0-1 taken out of the pool.
    fn reserved_node() -> ResourceResponse {
        ResourceResponse {
            total_cpus: 96,
            total_gpus: 8,
            total_mem_mb: 1_024_000,
            gpu_ids: (0..8).collect(),
            used_cpus: 26,
            used_gpus: 3,
            used_mem_mb: 65536,
            free_gpu_ids: vec![0, 3, 5, 6, 7],
            max_contiguous_free_gpus: 3,
            numa_nodes: vec![
                node(0, (0..48).collect(), 30, (0..4).collect(), vec![0, 3]),
                node(1, (48..96).collect(), 40, (4..8).collect(), vec![5, 6, 7]),
            ],
            shared: Some(SharedPoolResponse {
                cpus: 48,
                gpu_ids: vec![4, 5, 6, 7],
                mem_mb: 512_000,
                used_cpus: 8,
                used_gpus: 1,
                used_mem_mb: 49152,
                free_gpu_ids: vec![5, 6, 7],
                max_contiguous_free_gpus: 3,
            }),
            ..resources()
        }
    }

    #[test]
    fn resources_with_two_reservations() {
        let text = resources_view(&reserved_node(), &[active(), pending()]);
        insta::assert_snapshot!(text);
        let at = |head: &str| text.find(head).unwrap();
        assert!(at("│ Reservations") < at("│ SCOPE"), "{text}");
        assert!(at("│ SCOPE") < at("│ NUMA"), "{text}");
        assert_eq!(
            rows_from(&text, "│ SCOPE")[1..],
            [
                [
                    "shared",
                    "4-7",
                    "48-95",
                    "500G",
                    "GPU 1/4, CPU 8/48, 48G/500G"
                ],
                [
                    "araka",
                    "2-3",
                    "24-47",
                    "250G",
                    "GPU 1/2, CPU 8/24, 16G/250G"
                ],
                [
                    "tanaka",
                    "0-1",
                    "0-23",
                    "250G",
                    "GPU 0/2, CPU 0/24, 0G/250G"
                ],
            ],
            "{text}"
        );
    }

    /// The shared pool alone, as a server with reservations reports it, changes nothing.
    #[test]
    fn resources_without_reservations_are_shown_as_before() {
        let text = resources_view(&reserved_node(), &[]);
        let before = ResourceResponse {
            shared: None,
            ..reserved_node()
        };
        assert_eq!(text, resources_view(&before, &[]));
        assert!(!text.contains("SCOPE"), "{text}");
    }

    /// Without the server's numbers for the shared pool, only the reservations are listed.
    #[test]
    fn the_shared_row_needs_the_servers_numbers() {
        let res = ResourceResponse {
            shared: None,
            ..reserved_node()
        };
        let text = resources_view(&res, &[active()]);
        assert_eq!(
            rows_from(&text, "│ SCOPE")[1..],
            [[
                "araka",
                "2-3",
                "24-47",
                "250G",
                "GPU 1/2, CPU 8/24, 16G/250G"
            ]],
            "{text}"
        );
    }

    #[test]
    fn scope_table_escapes_control_characters() {
        let text = resources_view(&reserved_node(), &[hostile_reservation()]);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        let rows = rows_from(&text, "│ SCOPE");
        assert_eq!(
            rows[2][..4],
            [r"name\x1b[31m\x0aforged", "0-1", "0-23", "250G"],
            "{text}"
        );
    }

    /// sato's job in araka's reservation, which still waits for its GPUs.
    fn job_in_pending_reservation() -> JobResponse {
        let mut j = job("d4e5f6a1b2c3", "sato", Some("eval"), JobStatus::Queued);
        j.reservation = Some("araka".into());
        j.wait_reason = Some(WaitReason::ReservationPending);
        j
    }

    #[test]
    fn detail_of_a_job_waiting_for_its_reservation() {
        insta::assert_snapshot!(job_detail(&job_in_pending_reservation()));
    }

    #[test]
    fn waiting_row_names_each_reason() {
        for (reason, text) in [
            (WaitReason::ReservationPending, "reservation is pending"),
            (
                WaitReason::ExceedsReservation,
                "does not fit the reservation",
            ),
            (WaitReason::ExceedsShared, "does not fit the shared pool"),
        ] {
            let mut j = job("a1b2c3d4e5f6", "alice", None, JobStatus::Queued);
            j.wait_reason = Some(reason);
            let detail = job_detail(&j);
            assert_eq!(value(&detail, "Waiting"), text, "{detail}");
            assert!(!detail.contains("Reservation"), "{detail}");
        }
    }

    #[test]
    fn a_running_job_names_the_reservation_it_started_in() {
        let mut j = job("b2c3d4e5f6a1", "bob", Some("train"), JobStatus::Running);
        j.reservation = Some("lab\u{1b}[31m".into());
        let detail = job_detail(&j);
        let labels = labels(&detail);
        let at = labels.iter().position(|l| l == "Status").unwrap();
        assert_eq!(labels[at + 1..at + 3], ["Reservation", "CPUs"], "{detail}");
        assert_eq!(value(&detail, "Reservation"), r"lab\x1b[31m");
        assert!(!detail.contains("Waiting"), "{detail}");
    }

    #[test]
    fn detail_without_a_reservation_or_a_wait_has_neither_row() {
        let detail = job_detail(&job("a1b2c3d4e5f6", "alice", None, JobStatus::Queued));
        for label in ["Reservation", "Waiting"] {
            assert!(!detail.contains(label), "{label} in\n{detail}");
        }
    }

    #[test]
    fn table_with_reservations() {
        let mut jobs = three_jobs();
        jobs[0].reservation = Some("araka".into());
        jobs[1].reservation = Some("tanaka-lab".into());
        let text = job_table(&jobs, true);
        insta::assert_snapshot!(text);
        let rows = rows_from(&text, "╭");
        let column = rows[0].iter().position(|c| *c == "RSV").unwrap();
        assert_eq!(rows[0][column + 1], "SCRIPT", "{text}");
        let cells: Vec<&str> = rows[1..].iter().map(|r| r[column]).collect();
        assert_eq!(cells, ["araka", "tanaka-lab", "\u{2014}"]);
    }

    #[test]
    fn table_without_reservations_has_no_rsv_column() {
        for show_user in [true, false] {
            assert!(!job_table(&three_jobs(), show_user).contains("RSV"));
        }
    }

    #[test]
    fn rsv_column_is_at_least_as_wide_as_its_header() {
        let mut j = job("a1b2c3d4e5f6", "alice", None, JobStatus::Queued);
        j.reservation = Some("x".into());
        let text = job_table(&[j], false);
        assert!(
            text.lines().nth(1).unwrap().contains("│ RSV │ SCRIPT"),
            "{text}"
        );
        assert!(
            text.lines().nth(3).unwrap().contains("│ x   │ /home"),
            "{text}"
        );
    }

    #[test]
    fn reservation_line_of_a_submitted_job() {
        let mut j = job("a1b2c3d4e5f6", "tanaka", None, JobStatus::Queued);
        assert_eq!(reservation_line(&j, None), None);
        j.reservation = Some("tanaka".into());
        assert_eq!(
            reservation_line(&j, None).as_deref(),
            Some("Reservation: tanaka")
        );
    }

    #[test]
    fn reservation_line_says_when_a_pending_reservation_should_be_ready() {
        let mut j = job("a1b2c3d4e5f6", "tanaka", None, JobStatus::Queued);
        j.reservation = Some("tanaka".into());
        j.wait_reason = Some(WaitReason::ReservationPending);
        let mut r = pending();
        r.ready_by = Some(ts("2026-12-06T04:59:30Z"));
        assert_eq!(
            reservation_line(&j, Some(&r)).as_deref(),
            Some("Reservation: tanaka (pending, ready by 2026-12-06 05:00+00:00 at the latest)")
        );
        r.ready_by = None;
        r.blockers[1].ends_by = None;
        assert_eq!(
            reservation_line(&j, Some(&r)).as_deref(),
            Some("Reservation: tanaka (pending, no estimate: job 9b8c7d6e5f4a has no walltime)")
        );
        // The reservation could not be read, or became active since.
        assert_eq!(
            reservation_line(&j, None).as_deref(),
            Some("Reservation: tanaka (pending)")
        );
        assert_eq!(
            reservation_line(&j, Some(&active())).as_deref(),
            Some("Reservation: tanaka")
        );
    }

    #[test]
    fn reservation_line_escapes_control_characters() {
        let mut j = job("a1b2c3d4e5f6", "tanaka", None, JobStatus::Queued);
        j.reservation = Some("lab\n\u{1b}[2J".into());
        assert_eq!(
            reservation_line(&j, None).as_deref(),
            Some(r"Reservation: lab\x0a\x1b[2J")
        );
    }
}
