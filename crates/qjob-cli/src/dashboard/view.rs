//! Drawing of the dashboard: one frame from one [`DashData`], with no I/O.

use std::cmp::Reverse;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use qjob_api::job::JobResponse;
use qjob_api::reservation::{ReservationResponse, ReservationStatus};
use qjob_api::resource::ResourceResponse;
use qjob_core::job::JobStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, Widget};

use crate::table::{
    format_minute, id_ranges, members, shown, status_name, until, upper_bound_minute,
};

/// Number of jobs per status group, as the server counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// All jobs of all users.
    pub total: u64,
    /// Running and cancelling jobs.
    pub running: u64,
    /// Queued jobs.
    pub queued: u64,
    /// Jobs that finished successfully.
    pub done: u64,
    /// Jobs that failed.
    pub failed: u64,
}

/// Everything one frame shows.
#[derive(Clone, Debug)]
pub struct DashData {
    /// Resource configuration and usage; `None` before the first answer.
    pub resources: Option<ResourceResponse>,
    /// The jobs to list; a subset of the history, see [`Counts`] for the totals.
    pub jobs: Vec<JobResponse>,
    /// Job counts for the statistics panel and the panel titles.
    pub counts: Counts,
    /// Every reservation; without any, their panel is left out.
    pub reservations: Vec<ReservationResponse>,
    /// Why the last refresh failed; the data above is then from an earlier refresh.
    pub error: Option<String>,
    /// The time the frame is drawn at.
    pub now: Timestamp,
    /// The zone the times are shown in, with its daylight-saving rules.
    pub tz: TimeZone,
}

/// Longest queue shown.
pub const MAX_QUEUE_ROWS: usize = 20;
/// Most recent finished jobs shown.
pub const MAX_DONE_ROWS: usize = 10;
/// Most reservations listed; each holds a GPU at least, so there are rarely more.
const MAX_RESERVATION_ROWS: usize = 6;

const DASH: &str = "\u{2014}";
const BAR_WIDTH: usize = 20;
/// Width of the label column of the resources panel.
const LABEL_WIDTH: usize = 8;
/// Width of the bar column of the resources panel.
const BAR_COLUMN: usize = 26;
/// Rows of the middle band: resources and statistics.
const MIDDLE_HEIGHT: u16 = 10;

/// Draws the whole dashboard.
pub fn draw(frame: &mut Frame<'_>, data: &DashData, refresh: Duration) {
    let area = frame.area();
    let reserved = reservations_height(data.reservations.len());
    let free = area.height.saturating_sub(3 + MIDDLE_HEIGHT + reserved + 1);
    let [running_h, queued_h, recent_h] = split_rows(free);
    let heights = [3, MIDDLE_HEIGHT, reserved, running_h, queued_h, recent_h, 1];
    let [
        header,
        middle,
        reservations,
        running,
        queued,
        recent,
        footer,
    ] = stack(area, heights);
    let [resources, stats] =
        Layout::horizontal([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).areas(middle);

    let by_status = |wanted: &[JobStatus]| -> Vec<&JobResponse> {
        data.jobs
            .iter()
            .filter(|j| wanted.contains(&j.status))
            .collect()
    };
    let running_jobs = by_status(&[JobStatus::Running, JobStatus::Cancelling]);
    let queued_jobs = by_status(&[JobStatus::Queued]);
    let mut recent_jobs = by_status(&[JobStatus::Done, JobStatus::Failed, JobStatus::Cancelled]);
    recent_jobs.sort_by_key(|j| Reverse(j.finished_at));
    recent_jobs.truncate(MAX_DONE_ROWS);

    frame.render_widget(header_panel(data), header);
    frame.render_widget(
        resources_panel(data.resources.as_ref(), resources.width),
        resources,
    );
    frame.render_widget(stats_panel(&data.counts), stats);
    if !data.reservations.is_empty() {
        frame.render_widget(
            reservations_panel(&data.reservations, &data.tz),
            reservations,
        );
    }
    frame.render_widget(running_panel(&running_jobs, data), running);
    frame.render_widget(queued_panel(&queued_jobs, data), queued);
    frame.render_widget(recent_panel(&recent_jobs, &data.tz), recent);
    frame.render_widget(
        Line::styled(
            format!(
                " Refreshing every {:.0}s  {DASH}  Press q or Ctrl+C to exit",
                refresh.as_secs_f64()
            ),
            Modifier::DIM,
        ),
        footer,
    );
}

/// Splits `area` into rows of the given heights, top to bottom.
///
/// A height of 0 takes no part in the split: its area is empty, and the others are what they
/// would be without it.
fn stack<const N: usize>(area: Rect, heights: [u16; N]) -> [Rect; N] {
    let kept = heights
        .iter()
        .filter(|&&h| h > 0)
        .map(|&h| Constraint::Length(h));
    let mut parts = Layout::vertical(kept).split(area).to_vec().into_iter();
    heights.map(|h| {
        if h == 0 {
            Rect::default()
        } else {
            parts.next().unwrap_or_default()
        }
    })
}

/// Splits `free` rows among running, queued and recent: equal shares, at least 6, 6 and 4.
fn split_rows(free: u16) -> [u16; 3] {
    let share = free / 3;
    let extra = free % 3;
    let mut rows = [share, share, share];
    for slot in rows.iter_mut().take(usize::from(extra)) {
        *slot += 1;
    }
    [rows[0].max(6), rows[1].max(6), rows[2].max(4)]
}

/// Rows of the reservations panel: borders, header and one per reservation; none without any.
fn reservations_height(count: usize) -> u16 {
    if count == 0 {
        return 0;
    }
    u16::try_from(count.min(MAX_RESERVATION_ROWS)).map_or(0, |rows| rows + 3)
}

/// `HH:MM:SS` from `start` to `end` (default `now`), never negative; a dash without `start`.
pub fn elapsed(start: Option<Timestamp>, end: Option<Timestamp>, now: Timestamp) -> String {
    let Some(start) = start else {
        return DASH.to_owned();
    };
    let seconds = end
        .unwrap_or(now)
        .as_second()
        .saturating_sub(start.as_second())
        .max(0);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

/// `2025-06-01 21:00:00`: `time` in `tz`, without the offset.
fn local_time(time: Timestamp, tz: &TimeZone) -> String {
    let dt = tz.to_datetime(time);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// The name of the zone's offset at `time`, such as `JST`, or `EDT` in summer and `EST` in
/// winter; the offset, such as `+09:00`, where the zone has no name for it.
fn zone_name(time: Timestamp, tz: &TimeZone) -> String {
    let info = tz.to_offset_info(time);
    let name = info.abbreviation();
    if name.is_empty() || name.starts_with(['+', '-']) {
        let seconds = info.offset().seconds();
        let sign = if seconds < 0 { '-' } else { '+' };
        let seconds = seconds.unsigned_abs();
        format!("{sign}{:02}:{:02}", seconds / 3600, seconds % 3600 / 60)
    } else {
        name.to_owned()
    }
}

fn panel(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::bordered().title(title)
}

fn header_panel(data: &DashData) -> Paragraph<'static> {
    let line = match &data.error {
        Some(error) => Line::styled(
            format!("  Cannot reach API server: {error}"),
            Style::new().bold().red(),
        ),
        None => Line::from(vec![
            Span::styled("  qjob", Style::new().bold().cyan()),
            Span::raw("  Job Scheduler Dashboard    "),
            Span::styled(
                format!(
                    "{} {}",
                    local_time(data.now, &data.tz).replacen(' ', "  ", 1),
                    zone_name(data.now, &data.tz)
                ),
                Modifier::DIM,
            ),
        ]),
    };
    Paragraph::new(line)
        .block(Block::bordered())
        .style(Modifier::BOLD)
}

/// A bar of 20 cells and the percentage; `N/A` when there is nothing to measure.
fn bar(used: u32, total: u32, color: Color) -> Vec<Span<'static>> {
    if total == 0 {
        return vec![Span::styled("N/A", Modifier::DIM)];
    }
    let ratio = f64::from(used) / f64::from(total);
    let cells = u64::from(used) * BAR_WIDTH as u64 / u64::from(total);
    let filled = usize::try_from(cells).map_or(BAR_WIDTH, |c| c.min(BAR_WIDTH));
    let color = if ratio < 0.8 {
        color
    } else if ratio < 0.95 {
        Color::Yellow
    } else {
        Color::Red
    };
    vec![
        Span::styled(
            format!(
                "{}{}",
                "\u{2588}".repeat(filled),
                "\u{2591}".repeat(BAR_WIDTH - filled)
            ),
            color,
        ),
        Span::raw(format!("  {:.0}%", ratio * 100.0)),
    ]
}

/// One row of the resources panel; the detail moves to its own line when it does not fit.
fn resource_row(
    label: &str,
    middle: Vec<Span<'static>>,
    detail: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let used: usize = middle.iter().map(Span::width).sum();
    let mut spans = vec![
        Span::styled(format!("{label:>LABEL_WIDTH$}"), Modifier::DIM),
        Span::raw("  "),
    ];
    spans.extend(middle);
    let fits = LABEL_WIDTH + 2 + BAR_COLUMN + 2 + detail.chars().count() <= width;
    if detail.is_empty() {
        return vec![Line::from(spans)];
    }
    if fits {
        spans.push(Span::raw(" ".repeat(BAR_COLUMN.saturating_sub(used) + 2)));
        spans.push(Span::raw(detail.to_owned()));
        vec![Line::from(spans)]
    } else {
        vec![
            Line::from(spans),
            Line::from(format!("{}{detail}", " ".repeat(LABEL_WIDTH + 2))),
        ]
    }
}

fn resources_panel(resources: Option<&ResourceResponse>, outer_width: u16) -> Paragraph<'static> {
    let block = panel(Line::styled("Resources", Modifier::BOLD));
    let Some(r) = resources else {
        return Paragraph::new(Line::styled("Unavailable", Modifier::DIM)).block(block);
    };
    let width = usize::from(outer_width.saturating_sub(2));
    let free = |total: u32, used: u32| i64::from(total) - i64::from(used);
    let mut lines = resource_row(
        "CPU",
        bar(r.used_cpus, r.total_cpus, Color::Green),
        &format!(
            "{}/{}  ({} free)",
            r.used_cpus,
            r.total_cpus,
            free(r.total_cpus, r.used_cpus)
        ),
        width,
    );
    lines.extend(resource_row(
        "GPU",
        bar(r.used_gpus, r.total_gpus, Color::Blue),
        &format!(
            "{}/{}  ({} free)",
            r.used_gpus,
            r.total_gpus,
            free(r.total_gpus, r.used_gpus)
        ),
        width,
    ));
    // Free IDs are missing in the answer of an older server, which reads as no IDs while
    // GPUs are free; the row is left out then.
    let unreported = r.free_gpu_ids.is_empty() && r.used_gpus < r.total_gpus;
    if r.total_gpus > 0 && !unreported {
        let ids = r
            .free_gpu_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let block_len = if r.max_contiguous_free_gpus == 0 && !r.free_gpu_ids.is_empty() {
            String::new()
        } else {
            format!("max block {}", r.max_contiguous_free_gpus)
        };
        let ids = if ids.is_empty() { DASH.to_owned() } else { ids };
        lines.extend(resource_row(
            "Free IDs",
            vec![Span::raw(ids)],
            &block_len,
            width,
        ));
    }
    let free_gb = (f64::from(r.total_mem_mb) - f64::from(r.used_mem_mb)) / 1024.0;
    lines.extend(resource_row(
        "Memory",
        bar(r.used_mem_mb, r.total_mem_mb, Color::Magenta),
        &format!(
            "{}G/{}G  ({free_gb:.1}G free)",
            r.used_mem_mb / 1024,
            r.total_mem_mb / 1024
        ),
        width,
    ));
    Paragraph::new(lines).block(block)
}

fn stats_panel(counts: &Counts) -> Paragraph<'static> {
    let row = |label: &str, value: u64, style: Style| {
        Line::from(vec![
            Span::styled(format!("{label:>10}"), Modifier::DIM),
            Span::raw("    "),
            Span::styled(value.to_string(), style),
        ])
    };
    let bold = Style::new().bold();
    Paragraph::new(vec![
        row("Total", counts.total, bold),
        row("Running", counts.running, bold.green()),
        row("Queued", counts.queued, bold.yellow()),
        row("Done", counts.done, bold.cyan()),
        row("Failed", counts.failed, bold.red()),
    ])
    .block(panel(Line::styled("Statistics", Modifier::BOLD)))
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// A job table with `header` columns of the given widths; `placeholder` fills an empty one.
fn job_table<'a>(
    header: &[&'a str],
    widths: &[u16],
    color: Color,
    rows: Vec<Row<'a>>,
    placeholder: &'a str,
) -> Table<'a> {
    let rows = if rows.is_empty() {
        let mut cells = vec![Cell::from(Span::styled(placeholder, Modifier::DIM))];
        cells.resize(header.len(), Cell::default());
        vec![Row::new(cells)]
    } else {
        rows
    };
    Table::new(rows, widths.iter().map(|w| Constraint::Length(*w)))
        .header(Row::new(header.iter().copied()).style(Style::new().bold().fg(color)))
}

fn right(text: String) -> Cell<'static> {
    Cell::from(Text::from(text).right_aligned())
}

fn running_panel(jobs: &[&JobResponse], data: &DashData) -> impl Widget {
    let rows = jobs
        .iter()
        .map(|j| {
            Row::new([
                Cell::from(j.id.clone()),
                Cell::from(j.user.clone()),
                Cell::from(cut(j.name.as_deref().unwrap_or(""), 20)),
                right(j.req_cpus.to_string()),
                right(j.req_gpus.to_string()),
                right(j.req_mem_mb.to_string()),
                right(elapsed(j.started_at, None, data.now)),
            ])
        })
        .collect();
    let table = job_table(
        &["ID", "User", "Name", "CPU", "GPU", "Mem MB", "Elapsed"],
        &[36, 10, 20, 4, 4, 7, 10],
        Color::Green,
        rows,
        "No running jobs",
    );
    let title = format!("Running  ({})", data.counts.running);
    table.block(panel(Line::styled(title, Style::new().bold().green())))
}

fn queued_panel(jobs: &[&JobResponse], data: &DashData) -> impl Widget {
    let rows = jobs
        .iter()
        .take(MAX_QUEUE_ROWS)
        .map(|j| {
            Row::new([
                Cell::from(j.id.clone()),
                Cell::from(j.user.clone()),
                Cell::from(cut(j.name.as_deref().unwrap_or(""), 20)),
                right(j.req_cpus.to_string()),
                right(j.req_gpus.to_string()),
                right(j.priority.to_string()),
                right(elapsed(j.submitted_at, None, data.now)),
            ])
        })
        .collect();
    let table = job_table(
        &["ID", "User", "Name", "CPU", "GPU", "Pri", "Waiting"],
        &[36, 10, 20, 4, 4, 4, 10],
        Color::Yellow,
        rows,
        "Queue is empty",
    );
    let total = usize::try_from(data.counts.queued).unwrap_or(usize::MAX);
    let more = if total > MAX_QUEUE_ROWS {
        format!("  (+{} more)", total - MAX_QUEUE_ROWS)
    } else {
        String::new()
    };
    let title = format!("Queued  ({total}){more}");
    table.block(panel(Line::styled(title, Style::new().bold().yellow())))
}

/// Each reservation with its members, state, GPUs, end and, while pending, when it should be
/// ready.
fn reservations_panel(reservations: &[ReservationResponse], tz: &TimeZone) -> impl Widget {
    const HEADER: [&str; 6] = ["Name", "Members", "State", "GPUs", "Until", "Ready by"];
    let listed = &reservations[..reservations.len().min(MAX_RESERVATION_ROWS)];
    let cells: Vec<[String; 6]> = listed
        .iter()
        .map(|r| {
            let ready = match r.status {
                ReservationStatus::Pending => r
                    .ready_by
                    .map_or_else(|| "no estimate".to_owned(), |t| upper_bound_minute(t, tz)),
                ReservationStatus::Active => String::new(),
            };
            [
                shown(&r.name).into_owned(),
                members(r),
                status_name(r.status).to_owned(),
                id_ranges(&r.gpu_ids),
                until(r, |t| format_minute(t, tz)),
                ready,
            ]
        })
        .collect();
    // One cell more than the widest, as the job tables leave two blanks between columns.
    let widths: [u16; 6] = std::array::from_fn(|i| {
        let widest = cells
            .iter()
            .map(|row| row[i].chars().count())
            .chain([HEADER[i].len()])
            .max()
            .unwrap_or(0);
        u16::try_from(widest + 1).unwrap_or(u16::MAX)
    });
    let rows = cells
        .into_iter()
        .zip(listed)
        .map(|(row, r)| {
            let color = match r.status {
                ReservationStatus::Pending => Color::Yellow,
                ReservationStatus::Active => Color::Green,
            };
            Row::new(row.into_iter().enumerate().map(|(i, cell)| {
                if i == 2 {
                    Cell::from(Span::styled(cell, color))
                } else {
                    Cell::from(cell)
                }
            }))
        })
        .collect();
    let table = job_table(&HEADER, &widths, Color::Magenta, rows, "");
    let more = if reservations.len() > MAX_RESERVATION_ROWS {
        format!("  (+{} more)", reservations.len() - MAX_RESERVATION_ROWS)
    } else {
        String::new()
    };
    let title = format!("Reservations  ({}){more}", reservations.len());
    table.block(panel(Line::styled(title, Style::new().bold().magenta())))
}

fn recent_panel(jobs: &[&JobResponse], tz: &TimeZone) -> impl Widget {
    let rows = jobs
        .iter()
        .map(|j| {
            let color = if j.status == JobStatus::Done {
                Color::Green
            } else {
                Color::Red
            };
            Row::new([
                Cell::from(j.id.clone()),
                Cell::from(j.user.clone()),
                Cell::from(cut(j.name.as_deref().unwrap_or(""), 20)),
                Cell::from(Span::styled(j.status.as_str(), color)),
                right(
                    j.exit_code
                        .map_or_else(|| DASH.to_owned(), |c| c.to_string()),
                ),
                Cell::from(
                    j.finished_at
                        .map_or_else(|| DASH.to_owned(), |t| local_time(t, tz)),
                ),
            ])
        })
        .collect();
    let table = job_table(
        &["ID", "User", "Name", "Status", "Exit", "Finished"],
        &[36, 10, 20, 10, 5, 20],
        Color::Cyan,
        rows,
        "No completed jobs",
    );
    table.block(panel(Line::styled(
        "Recently Completed",
        Style::new().bold().cyan(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qjob_api::job::JobResponse;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::{Value, json};

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn now() -> Timestamp {
        ts("2025-06-01T12:00:00Z")
    }

    #[test]
    fn times_are_local_and_name_their_zone() {
        let new_york = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let winter = ts("2025-01-15T12:00:00Z");
        assert_eq!(local_time(now(), &new_york), "2025-06-01 08:00:00");
        assert_eq!(zone_name(now(), &new_york), "EDT");
        assert_eq!(local_time(winter, &new_york), "2025-01-15 07:00:00");
        assert_eq!(zone_name(winter, &new_york), "EST");
        assert_eq!(zone_name(now(), &TimeZone::UTC), "UTC");
        // A zone without a name for its offset shows the offset.
        let fixed = TimeZone::fixed(jiff::tz::offset(9));
        assert_eq!(zone_name(now(), &fixed), "+09:00");

        let mut d = data(None, vec![]);
        d.tz = TimeZone::posix("JST-9").unwrap();
        let text = render_sized(&d, 120, 40);
        assert!(text.contains("2025-06-01  21:00:00 JST"), "{text}");
    }

    /// A queued job of alice; `patch` overrides fields of the JSON.
    fn job(patch: &Value) -> JobResponse {
        let mut base = json!({
            "id": "aaaaaaaa-0000-0000-0000-000000000001", "user": "alice", "name": "test-job",
            "status": "queued", "req_cpus": 2, "req_gpus": 1, "req_mem_mb": 4096,
            "priority": 50, "submitted_at": "2025-01-01T12:00:00Z", "started_at": null,
            "finished_at": null, "exit_code": null, "log_stdout": null, "log_stderr": null,
            "workdir": null,
        });
        base.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn numbered(n: usize, status: &str) -> Vec<JobResponse> {
        (0..n)
            .map(|i| {
                job(&json!({
                    "id": format!("aaaaaaaa-0000-0000-0000-{i:012}"),
                    "status": status,
                    "started_at": "2025-06-01T11:00:00Z",
                    "finished_at": "2025-06-01T10:00:00Z",
                }))
            })
            .collect()
    }

    fn resources(patch: &Value) -> ResourceResponse {
        let mut base = json!({
            "total_cpus": 32, "total_gpus": 4, "total_mem_mb": 131_072,
            "max_walltime_sec": null, "gpu_ids": [0, 1, 2, 3], "used_cpus": 8,
            "used_gpus": 2, "used_mem_mb": 32768, "free_gpu_ids": [0, 2, 3],
            "max_contiguous_free_gpus": 2,
        });
        base.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn counts_of(jobs: &[JobResponse]) -> Counts {
        let n = |f: fn(&str) -> bool| jobs.iter().filter(|j| f(j.status.as_str())).count() as u64;
        Counts {
            total: jobs.len() as u64,
            running: n(|s| s == "running" || s == "cancelling"),
            queued: n(|s| s == "queued"),
            done: n(|s| s == "done"),
            failed: n(|s| s == "failed"),
        }
    }

    fn data(resources: Option<ResourceResponse>, jobs: Vec<JobResponse>) -> DashData {
        DashData {
            resources,
            counts: counts_of(&jobs),
            jobs,
            reservations: vec![],
            error: None,
            now: now(),
            tz: TimeZone::UTC,
        }
    }

    fn render_sized(data: &DashData, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(frame, data, Duration::from_secs(3)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut lines = Vec::new();
        for y in 0..height {
            let line: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }

    fn render(data: &DashData) -> String {
        render_sized(data, 120, 40)
    }

    fn with_resources(patch: &Value) -> String {
        render(&data(Some(resources(patch)), vec![]))
    }

    mod elapsed {
        use super::*;

        #[test]
        fn returns_dash_when_start_is_none() {
            assert_eq!(elapsed(None, None, now()), "\u{2014}");
        }

        #[test]
        fn zero_elapsed() {
            assert_eq!(elapsed(Some(now()), None, now()), "00:00:00");
        }

        #[test]
        fn one_hour() {
            let start = ts("2025-06-01T11:00:00Z");
            assert_eq!(elapsed(Some(start), None, now()), "01:00:00");
        }

        #[test]
        fn mixed_hms() {
            let start = ts("2025-06-01T09:29:45Z");
            assert_eq!(elapsed(Some(start), None, now()), "02:30:15");
        }

        #[test]
        fn naive_start_treated_as_utc() {
            let naive = job(&json!({"started_at": "2025-06-01T11:00:00"}));
            assert_eq!(elapsed(naive.started_at, None, now()), "01:00:00");
        }

        #[test]
        fn never_returns_negative() {
            let start = ts("2025-06-01T13:00:00Z");
            assert_eq!(elapsed(Some(start), None, now()), "00:00:00");
        }

        #[test]
        fn counts_up_to_the_end_when_given() {
            let (start, end) = (ts("2025-06-01T08:00:00Z"), ts("2025-06-01T09:00:01Z"));
            assert_eq!(elapsed(Some(start), Some(end), now()), "01:00:01");
        }

        #[test]
        fn hours_do_not_wrap_at_a_day() {
            let start = ts("2025-05-30T10:00:00Z");
            assert_eq!(elapsed(Some(start), None, now()), "50:00:00");
        }
    }

    mod header {
        use super::*;

        #[test]
        fn no_error_contains_qjob() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(text.to_lowercase().contains("qjob"));
        }

        #[test]
        fn error_message_is_displayed() {
            let mut d = data(None, vec![]);
            d.error = Some("Connection refused".into());
            let text = render(&d);
            insta::assert_snapshot!(text);
            assert!(text.contains("Connection refused"));
        }

        #[test]
        fn no_error_contains_timestamp_digits() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(
                text.lines()
                    .nth(1)
                    .unwrap()
                    .contains("2025-06-01  12:00:00")
            );
        }
    }

    mod resources {
        use super::*;

        #[test]
        fn unavailable_when_none() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(text.contains("Unavailable"));
        }

        #[test]
        fn cpu_usage_displayed() {
            let text = with_resources(&json!({"total_cpus": 32, "used_cpus": 8}));
            insta::assert_snapshot!(text);
            assert!(text.contains("8/32  (24 free)"));
        }

        #[test]
        fn gpu_usage_displayed() {
            let text = with_resources(&json!({"total_gpus": 4, "used_gpus": 2}));
            insta::assert_snapshot!(text);
            assert!(text.contains("2/4  (2 free)"));
        }

        #[test]
        fn memory_in_gigabytes() {
            let text = with_resources(&json!({"total_mem_mb": 131_072, "used_mem_mb": 65536}));
            insta::assert_snapshot!(text);
            assert!(text.contains("64G/128G  (64.0G free)"));
        }

        #[test]
        fn zero_total_gpu_shows_na() {
            let text = with_resources(&json!({
                "total_gpus": 0, "used_gpus": 0, "gpu_ids": [], "free_gpu_ids": [],
                "max_contiguous_free_gpus": 0,
            }));
            insta::assert_snapshot!(text);
            assert!(text.contains("N/A"));
        }

        #[test]
        fn free_gpu_ids_and_largest_block_displayed() {
            let text = with_resources(&json!({
                "free_gpu_ids": [0, 2, 3], "max_contiguous_free_gpus": 2,
            }));
            insta::assert_snapshot!(text);
            assert!(text.contains("Free IDs"));
            assert!(text.contains("0,2,3"));
            assert!(text.contains("max block 2"));
        }

        /// An older server omits both fields; they arrive as empty and 0 while GPUs are free.
        #[test]
        fn free_gpu_row_omitted_when_server_did_not_report_it() {
            let text = with_resources(&json!({
                "used_gpus": 2, "free_gpu_ids": [], "max_contiguous_free_gpus": 0,
            }));
            insta::assert_snapshot!(text);
            assert!(!text.contains("Free IDs"));
            assert!(!text.contains("max block"));
        }

        #[test]
        fn free_gpu_row_omitted_without_gpus() {
            let text = with_resources(&json!({
                "total_gpus": 0, "used_gpus": 0, "gpu_ids": [], "free_gpu_ids": [],
                "max_contiguous_free_gpus": 0,
            }));
            insta::assert_snapshot!(text);
            assert!(!text.contains("Free IDs"));
            assert!(!text.contains("max block"));
        }

        #[test]
        fn no_free_gpu_ids_shows_dash_and_zero_block() {
            let text = with_resources(&json!({
                "total_gpus": 4, "used_gpus": 4, "free_gpu_ids": [],
                "max_contiguous_free_gpus": 0,
            }));
            insta::assert_snapshot!(text);
            let line = text.lines().find(|l| l.contains("Free IDs")).unwrap();
            assert!(line.contains('\u{2014}'));
            assert!(line.contains("max block 0"));
        }

        /// The block length is 0 only when it was not reported, so it is left out.
        #[test]
        fn free_gpu_ids_without_largest_block() {
            let text = with_resources(&json!({
                "free_gpu_ids": [0, 2], "max_contiguous_free_gpus": 0,
            }));
            insta::assert_snapshot!(text);
            assert!(text.contains("0,2"));
            assert!(!text.contains("max block"));
        }
    }

    mod stats {
        use super::*;

        fn with_counts(counts: Counts) -> String {
            let mut d = data(None, vec![]);
            d.counts = counts;
            render(&d)
        }

        #[test]
        fn all_counts_present() {
            let text = with_counts(Counts {
                total: 10,
                running: 3,
                queued: 5,
                done: 1,
                failed: 1,
            });
            insta::assert_snapshot!(text);
            for line in ["Total    ", "Running", "Queued", "Done", "Failed"] {
                assert!(text.contains(line), "{line}");
            }
            let stats = |label: &str| {
                let line = text.lines().find(|l| l.contains(label)).unwrap();
                line.split_once(label)
                    .unwrap()
                    .1
                    .trim_matches(|c: char| !c.is_ascii_digit())
                    .to_owned()
            };
            assert!(stats("Total").starts_with("10"));
            assert!(stats("Running").starts_with('3'));
            assert!(stats("Queued").starts_with('5'));
        }

        #[test]
        fn labels_present() {
            let text = with_counts(Counts::default());
            insta::assert_snapshot!(text);
            for label in ["Total", "Running", "Queued", "Done", "Failed", "Statistics"] {
                assert!(text.contains(label), "{label}");
            }
        }
    }

    mod running {
        use super::*;

        fn running_job(patch: &Value) -> JobResponse {
            let mut patch = patch.clone();
            let fields = patch.as_object_mut().unwrap();
            fields.insert("status".into(), json!("running"));
            fields
                .entry("started_at")
                .or_insert(json!("2025-06-01T10:00:00Z"));
            job(&patch)
        }

        #[test]
        fn empty_shows_placeholder() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(text.contains("No running jobs"));
            assert!(text.contains("Running  (0)"));
        }

        #[test]
        fn job_id_displayed() {
            let j = running_job(&json!({}));
            let text = render(&data(None, vec![j.clone()]));
            insta::assert_snapshot!(text);
            assert!(text.contains(&j.id));
            assert!(text.contains("02:00:00"));
            for column in ["ID", "User", "Name", "CPU", "GPU", "Mem MB", "Elapsed"] {
                assert!(text.contains(column), "{column}");
            }
        }

        #[test]
        fn job_user_displayed() {
            let text = render(&data(None, vec![running_job(&json!({"user": "bob"}))]));
            insta::assert_snapshot!(text);
            assert!(text.contains("bob"));
        }

        #[test]
        fn count_in_title() {
            let jobs = numbered(3, "running");
            let text = render(&data(None, jobs));
            insta::assert_snapshot!(text);
            assert!(text.contains("Running  (3)"));
        }

        #[test]
        fn a_list_longer_than_the_panel_is_cut_off() {
            let text = render(&data(None, numbered(40, "running")));
            insta::assert_snapshot!(text);
            assert!(text.contains("Running  (40)"));
            assert!(text.contains("aaaaaaaa-0000-0000-0000-000000000000"));
            assert!(!text.contains("aaaaaaaa-0000-0000-0000-000000000039"));
            assert_eq!(text.lines().count(), 40);
        }

        #[test]
        fn cancelling_jobs_are_listed_and_names_are_cut_at_20() {
            let j = job(&json!({
                "status": "cancelling", "started_at": "2025-06-01T11:59:00Z",
                "name": "abcdefghijklmnopqrstuvwxyz",
            }));
            let text = render(&data(None, vec![j]));
            assert!(text.contains("abcdefghijklmnopqrst "));
            assert!(!text.contains("abcdefghijklmnopqrstu"));
            assert!(text.contains("00:01:00"));
        }
    }

    mod queued {
        use super::*;

        #[test]
        fn empty_shows_placeholder() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(text.contains("Queue is empty"));
        }

        #[test]
        fn priority_displayed() {
            let text = render(&data(None, vec![job(&json!({"priority": 80}))]));
            insta::assert_snapshot!(text);
            assert!(text.contains("80"));
            assert!(text.contains("Waiting"));
        }

        #[test]
        fn overflow_shows_more_suffix() {
            let text = render(&data(None, numbered(25, "queued")));
            insta::assert_snapshot!(text);
            assert!(text.contains("Queued  (25)  (+5 more)"));
        }

        #[test]
        fn no_overflow_within_limit() {
            let text = render(&data(None, numbered(5, "queued")));
            insta::assert_snapshot!(text);
            assert!(!text.contains("more"));
        }

        #[test]
        fn the_count_comes_from_the_totals_not_from_the_listed_jobs() {
            let mut d = data(None, numbered(20, "queued"));
            d.counts.queued = 87;
            assert!(render(&d).contains("Queued  (87)  (+67 more)"));
        }
    }

    mod recent {
        use super::*;

        fn finished(patch: &Value) -> JobResponse {
            let mut patch = patch.clone();
            patch
                .as_object_mut()
                .unwrap()
                .entry("finished_at")
                .or_insert(json!("2025-06-01T10:00:00Z"));
            job(&patch)
        }

        #[test]
        fn empty_shows_placeholder() {
            let text = render(&data(None, vec![]));
            insta::assert_snapshot!(text);
            assert!(text.contains("No completed jobs"));
            assert!(text.contains("Recently Completed"));
        }

        #[test]
        fn done_job_displayed() {
            let j = finished(&json!({"status": "done", "exit_code": 0}));
            let text = render(&data(None, vec![j.clone()]));
            insta::assert_snapshot!(text);
            assert!(text.contains(&j.id));
            assert!(text.contains("done"));
            assert!(text.contains("2025-06-01 10:00:00"));
        }

        #[test]
        fn failed_job_and_exit_code_displayed() {
            let j = finished(&json!({"status": "failed", "exit_code": 1}));
            let text = render(&data(None, vec![j]));
            insta::assert_snapshot!(text);
            assert!(text.contains("failed"));
            assert!(text.contains(" 1 "));
        }

        #[test]
        fn exit_code_dash_when_none() {
            let j = finished(&json!({"status": "done", "exit_code": null}));
            let text = render(&data(None, vec![j]));
            insta::assert_snapshot!(text);
            let line = text.lines().find(|l| l.contains("test-job")).unwrap();
            assert!(line.contains('\u{2014}'));
        }

        #[test]
        fn newest_ten_come_first_and_cancelled_jobs_are_included() {
            let jobs: Vec<JobResponse> = (0..12)
                .map(|i| {
                    finished(&json!({
                        "id": format!("job-{i:02}"),
                        "status": if i == 11 { "cancelled" } else { "done" },
                        "finished_at": format!("2025-06-01T10:{i:02}:00Z"),
                    }))
                })
                .collect();
            let text = render_sized(&data(None, jobs), 120, 60);
            let ids: Vec<&str> = text
                .lines()
                .filter_map(|l| l.split("job-").nth(1))
                .map(|s| &s[..2])
                .collect();
            assert_eq!(
                ids,
                ["11", "10", "09", "08", "07", "06", "05", "04", "03", "02"]
            );
            assert!(text.contains("cancelled"));
        }
    }

    mod reservations {
        use qjob_api::reservation::ReservationResponse;

        use super::*;

        /// A reservation; `patch` overrides fields of the JSON.
        fn reservation(patch: &Value) -> ReservationResponse {
            let mut base = json!({
                "name": "araka", "owner": "araka", "members": ["sato"], "gpu_ids": [2, 3],
                "cpu_ids": (16..24).collect::<Vec<u32>>(), "mem_mb": 65536, "status": "active",
                "created_at": "2025-06-01T09:00:00Z", "activated_at": "2025-06-01T09:00:00Z",
                "expires_at": "2025-06-08T09:00:00Z", "duration_sec": null, "used_gpus": 1,
                "used_cpus": 4, "used_mem_mb": 16384, "free_gpu_ids": [3],
            });
            base.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            serde_json::from_value(base).unwrap()
        }

        /// araka's reservation of GPUs 2-3, shared with sato, until 2025-06-08 09:00.
        pub fn active() -> ReservationResponse {
            reservation(&json!({}))
        }

        /// tanaka's reservation of GPUs 0-1 for three days, ready by 15:00 at the latest.
        pub fn pending() -> ReservationResponse {
            reservation(&json!({
                "name": "tanaka", "owner": "tanaka", "members": [], "gpu_ids": [0, 1],
                "cpu_ids": (0..8).collect::<Vec<u32>>(), "status": "pending",
                "activated_at": null, "expires_at": null, "duration_sec": 259_200,
                "used_gpus": 0, "used_cpus": 0, "used_mem_mb": 0, "free_gpu_ids": [0],
                "blockers": [{
                    "job_id": "3f2a91c0d4e7", "user": "suzuki", "gpus": [1], "cpus": [0, 1],
                    "ends_by": "2025-06-01T14:59:30Z",
                }],
                "ready_by": "2025-06-01T14:59:30Z",
            }))
        }

        fn with_reservations(reservations: Vec<ReservationResponse>) -> DashData {
            let mut d = data(Some(resources(&json!({}))), vec![]);
            d.reservations = reservations;
            d
        }

        fn line_of<'a>(text: &'a str, name: &str) -> &'a str {
            text.lines()
                .find(|l| l.contains(&format!("\u{2502}{name} ")))
                .unwrap_or_else(|| panic!("no row of {name} in\n{text}"))
        }

        #[test]
        fn an_active_and_a_pending_one() {
            let text = render(&with_reservations(vec![active(), pending()]));
            insta::assert_snapshot!(text);
            assert!(text.contains("Reservations  (2)"), "{text}");
            for column in ["Name", "Members", "State", "GPUs", "Until", "Ready by"] {
                assert!(text.contains(column), "{column}");
            }
            let row = line_of(&text, "araka");
            for cell in ["araka, sato", "active", "2-3", "2025-06-08 09:00+00:00"] {
                assert!(row.contains(cell), "{cell} in {row}");
            }
            let row = line_of(&text, "tanaka");
            for cell in ["pending", "0-1", "3d after ready", "2025-06-01 15:00+00:00"] {
                assert!(row.contains(cell), "{cell} in {row}");
            }
            for title in ["Resources", "Statistics", "Running", "Queued", "Recently"] {
                assert!(text.contains(title), "{title}");
            }
        }

        #[test]
        fn a_pending_one_without_an_estimate() {
            let mut r = pending();
            r.ready_by = None;
            r.blockers[0].ends_by = None;
            let text = render(&with_reservations(vec![r]));
            assert!(line_of(&text, "tanaka").contains("no estimate"), "{text}");
            assert!(text.contains("Reservations  (1)"), "{text}");
        }

        /// An active reservation has nothing to wait for, so its last cell stays empty.
        #[test]
        fn an_active_one_has_no_estimate() {
            let text = render(&with_reservations(vec![active()]));
            let row = line_of(&text, "araka");
            assert!(
                row.trim_end_matches('\u{2502}')
                    .trim_end()
                    .ends_with("+00:00"),
                "{row}"
            );
            assert!(!row.contains("estimate"), "{row}");
        }

        #[test]
        fn no_panel_without_reservations() {
            let text = render(&with_reservations(vec![]));
            assert!(!text.contains("Reservations"), "{text}");
        }

        #[test]
        fn names_are_escaped() {
            let mut r = active();
            r.name = "lab\u{1b}[2J".into();
            r.members = vec!["x\ny".into()];
            let text = render(&with_reservations(vec![r]));
            assert!(text.contains(r"lab\x1b[2J"), "{text}");
            assert!(text.contains(r"araka, x\x0ay"), "{text}");
        }

        /// Reservations are few, one GPU each at least; past the panel's rows they are counted.
        #[test]
        fn a_long_list_is_cut_off_and_counted() {
            let many: Vec<ReservationResponse> = (0..12)
                .map(|i| {
                    let mut r = active();
                    r.name = format!("rsv-{i:02}");
                    r
                })
                .collect();
            let text = render(&with_reservations(many));
            assert!(text.contains("Reservations  (12)  (+6 more)"), "{text}");
            assert!(text.contains("rsv-05"), "{text}");
            assert!(!text.contains("rsv-06"), "{text}");
            for title in ["Running  (0)", "Queued  (0)", "Recently Completed"] {
                assert!(text.contains(title), "{title} in\n{text}");
            }
            assert!(text.contains("Refreshing every 3s"), "{text}");
        }

        #[test]
        fn small_terminals_do_not_panic() {
            let d = with_reservations(vec![active(), pending()]);
            for (w, h) in [
                (60, 15),
                (20, 5),
                (1, 1),
                (0, 0),
                (200, 3),
                (3, 60),
                (40, 20),
            ] {
                render_sized(&d, w, h);
            }
            insta::assert_snapshot!(render_sized(&d, 60, 15));
        }
    }

    mod layout {
        use super::*;

        fn busy() -> DashData {
            let mut jobs = numbered(2, "running");
            jobs.extend(numbered(3, "queued"));
            jobs.push(job(&json!({
                "id": "bbbbbbbb-0000-0000-0000-000000000002", "status": "failed",
                "exit_code": 2, "finished_at": "2025-06-01T11:30:00Z",
            })));
            data(Some(resources(&json!({}))), jobs)
        }

        #[test]
        fn renders_without_error() {
            let text = render(&busy());
            insta::assert_snapshot!(text);
            for title in [
                "Resources",
                "Statistics",
                "Running",
                "Queued",
                "Recently Completed",
            ] {
                assert!(text.contains(title), "{title}");
            }
            assert!(text.contains("Refreshing every 3s"));
            assert!(text.contains("Press q or Ctrl+C to exit"));
        }

        #[test]
        fn connection_error_shows_error_in_header() {
            let mut d = data(None, vec![]);
            d.error = Some("Connection refused".into());
            let text = render(&d);
            insta::assert_snapshot!(text);
            assert!(text.contains("Cannot reach API server: Connection refused"));
            assert!(!text.contains("Job Scheduler Dashboard"));
        }

        #[test]
        fn an_error_keeps_the_previous_data_on_screen() {
            let mut d = busy();
            d.error = Some("timed out".into());
            let text = render(&d);
            insta::assert_snapshot!(text);
            assert!(text.contains("Cannot reach API server: timed out"));
            assert!(text.contains("8/32  (24 free)"));
            assert!(text.contains("aaaaaaaa-0000-0000-0000-000000000000"));
        }

        /// The middle pane has a fixed height; at 100 columns every row wraps.
        #[test]
        fn memory_row_stays_visible_next_to_the_free_ids_row() {
            let d = data(
                Some(resources(&json!({
                    "total_gpus": 8, "used_gpus": 3, "gpu_ids": [0, 1, 2, 3, 4, 5, 6, 7],
                    "free_gpu_ids": [0, 1, 5, 6, 7], "max_contiguous_free_gpus": 3,
                }))),
                vec![],
            );
            let text = render_sized(&d, 100, 40);
            insta::assert_snapshot!(text);
            assert!(text.contains("0,1,5,6,7"));
            assert!(text.contains("max block 3"));
            assert!(text.contains("32G/128G"));
            assert!(text.contains("G free"));
        }

        #[test]
        fn small_terminals_do_not_panic() {
            for (w, h) in [(60, 15), (20, 5), (1, 1), (0, 0), (200, 3), (3, 60)] {
                render_sized(&busy(), w, h);
            }
            insta::assert_snapshot!(render_sized(&busy(), 60, 15));
        }

        /// A reservation adds its panel and takes its rows from the job panels below.
        #[test]
        fn reservations_take_rows_from_the_job_panels() {
            let mut d = busy();
            let without = render(&d);
            d.reservations = vec![reservations::active(), reservations::pending()];
            let with = render(&d);
            let row_of = |text: &str, title: &str| text.lines().position(|l| l.contains(title));
            assert_eq!(row_of(&without, "Reservations"), None);
            assert_eq!(row_of(&with, "Reservations"), Some(13));
            assert_eq!(row_of(&without, "Running  (2)"), Some(13));
            assert_eq!(row_of(&with, "Running  (2)"), Some(18));
            for text in [&without, &with] {
                assert_eq!(text.lines().count(), 40);
                assert!(text.contains("Refreshing every 3s"), "{text}");
            }
        }

        #[test]
        fn empty_data_renders_every_placeholder() {
            let text = render(&data(None, vec![]));
            for placeholder in [
                "Unavailable",
                "No running jobs",
                "Queue is empty",
                "No completed jobs",
            ] {
                assert!(text.contains(placeholder), "{placeholder}");
            }
        }
    }
}
