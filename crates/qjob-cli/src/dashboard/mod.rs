//! The `qjob dash` terminal dashboard.
//!
//! [`view`] draws a frame from plain data; this module fetches the data through the API client
//! and runs the event loop on the terminal.

pub mod view;

use std::future::Future;
use std::io::{self, stdout};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use crossterm::cursor::Show;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use qjob_api::job::{JobListQuery, JobResponse};
use qjob_api::reservation::ReservationResponse;
use qjob_api::resource::ResourceResponse;
use qjob_client::{Client, ClientError};
use ratatui::DefaultTerminal;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval, sleep_until};

use self::view::{Counts, DashData, MAX_DONE_ROWS, MAX_QUEUE_ROWS};
use crate::cmd::reservations_or_none;

/// How often the screen is redrawn for the clock and the elapsed times.
const CLOCK_TICK: Duration = Duration::from_secs(1);
/// How often the input thread looks at its stop flag.
const INPUT_POLL: Duration = Duration::from_millis(100);

/// What one refresh brings back.
struct Fetched {
    resources: ResourceResponse,
    jobs: Vec<JobResponse>,
    counts: Counts,
    reservations: Vec<ReservationResponse>,
}

type Fetch<'a> = Pin<Box<dyn Future<Output = Result<Fetched, ClientError>> + 'a>>;

/// Runs the dashboard until `q` or Ctrl-C; refreshes every `refresh`.
///
/// The terminal is put back on every way out, a panic included.
///
/// # Errors
///
/// When the terminal cannot be set up or read.
pub async fn run(client: Client, refresh: Duration) -> anyhow::Result<()> {
    let _restore = Restore;
    let mut terminal = ratatui::try_init().context("cannot set up the terminal")?;
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, mut input) = mpsc::unbounded_channel();
    let reader = spawn_input(tx, Arc::clone(&stop));
    let result = event_loop(&mut terminal, &client, refresh, &mut input).await;
    stop.store(true, Ordering::Relaxed);
    let _ = reader.join();
    result
}

/// Puts the terminal back when dropped.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        ratatui::restore();
        let _ = execute!(stdout(), Show);
    }
}

/// Reads terminal events on a thread of its own, so a slow fetch never delays a key press.
fn spawn_input(
    tx: mpsc::UnboundedSender<io::Result<Event>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let next = match event::poll(INPUT_POLL) {
                Ok(true) => event::read().map(Some),
                Ok(false) => Ok(None),
                Err(e) => Err(e),
            };
            let failed = next.is_err();
            if let Some(item) = next.transpose() {
                if tx.send(item).is_err() || failed {
                    break;
                }
            } else if failed {
                break;
            }
        }
    })
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    client: &Client,
    refresh: Duration,
    input: &mut mpsc::UnboundedReceiver<io::Result<Event>>,
) -> anyhow::Result<()> {
    let mut data = DashData {
        resources: None,
        jobs: Vec::new(),
        counts: Counts::default(),
        reservations: Vec::new(),
        error: None,
        now: Timestamp::now(),
        tz: TimeZone::system(),
    };
    let mut fetch: Option<Fetch<'_>> = None;
    let mut next_fetch = Instant::now();
    let mut signals = Signals::new()?;
    let mut clock = interval(CLOCK_TICK);
    loop {
        data.now = Timestamp::now();
        terminal.draw(|frame| view::draw(frame, &data, refresh))?;
        tokio::select! {
            () = sleep_until(next_fetch), if fetch.is_none() => {
                fetch = Some(Box::pin(fetch_all(client)));
            }
            result = async { fetch.as_mut().expect("guarded").await }, if fetch.is_some() => {
                fetch = None;
                next_fetch = Instant::now() + refresh;
                match result {
                    Ok(fetched) => {
                        data.resources = Some(fetched.resources);
                        data.jobs = fetched.jobs;
                        data.counts = fetched.counts;
                        data.reservations = fetched.reservations;
                        data.error = None;
                    }
                    Err(e) => data.error = Some(describe(&e)),
                }
            }
            _ = clock.tick() => {}
            () = signals.recv() => return Ok(()),
            event = input.recv() => match event {
                Some(Ok(event)) if is_quit(&event) => return Ok(()),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e).context("cannot read the keyboard"),
                None => return Ok(()),
            },
        }
    }
}

/// The signals that end the dashboard like `q`: SIGTERM and SIGHUP.
struct Signals {
    term: Signal,
    hangup: Signal,
}

impl Signals {
    fn new() -> io::Result<Self> {
        Ok(Self {
            term: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    /// Completes when one of the signals arrives.
    async fn recv(&mut self) {
        tokio::select! {
            _ = self.term.recv() => {}
            _ = self.hangup.recv() => {}
        }
    }
}

/// Whether the key press asks to leave: `q` or Ctrl-C.
fn is_quit(event: &Event) -> bool {
    let Event::Key(key) = event else {
        return false;
    };
    key.kind == KeyEventKind::Press
        && match key.code {
            KeyCode::Char('q') => true,
            KeyCode::Char('c') => key.modifiers.contains(KeyModifiers::CONTROL),
            _ => false,
        }
}

/// The error as the header shows it.
fn describe(error: &ClientError) -> String {
    match error {
        ClientError::Connect { url, reason } => format!("{url}: {reason}"),
        other => other.to_string(),
    }
}

/// One refresh: the resources, the reservations, every running job, the first queued jobs, the
/// newest finished jobs, and the counts the statistics need.
///
/// The running jobs are few by nature, and only their number of rows is bounded by the screen,
/// so all of them are asked for. The queue and the history can be long, so only the rows that
/// can be shown are requested, plus one `limit=1` request per count that the lists do not
/// carry (all jobs, done, failed). The history is never fetched in full.
async fn fetch_all(client: &Client) -> Result<Fetched, ClientError> {
    let query = |state: Option<&str>, sort: &str, limit: usize| JobListQuery {
        user: None,
        all_users: true,
        state: state.map(str::to_owned),
        since: None,
        sort: sort.to_owned(),
        limit: u32::try_from(limit).unwrap_or(u32::MAX),
        offset: 0,
    };
    let running_q = query(Some("running,cancelling"), "submitted", 1);
    let queued_q = query(Some("queued"), "submitted", MAX_QUEUE_ROWS);
    let recent_q = query(Some("done,failed,cancelled"), "finished", MAX_DONE_ROWS);
    let (total_q, done_q, failed_q) = (
        query(None, "submitted", 1),
        query(Some("done"), "submitted", 1),
        query(Some("failed"), "submitted", 1),
    );
    let (resources, reservations, running, queued, recent, total, done, failed) = tokio::try_join!(
        client.resources(),
        reservations_or_none(client),
        client.all_jobs(&running_q),
        client.jobs(&queued_q),
        client.jobs(&recent_q),
        client.jobs(&total_q),
        client.jobs(&done_q),
        client.jobs(&failed_q),
    )?;
    let counts = Counts {
        total: total.total,
        running: running.len() as u64,
        queued: queued.total,
        done: done.total,
        failed: failed.total,
    };
    let jobs = [running, queued.jobs, recent.jobs].concat();
    Ok(Fetched {
        resources,
        jobs,
        counts,
        reservations,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{StatusCode, Uri};
    use crossterm::event::{KeyEvent, KeyEventState};
    use nix::sys::signal::{Signal as Sig, raise};
    use qjob_client::ClientConfig;
    use serde_json::{Value, json};

    use super::*;

    type Seen = Arc<Mutex<Vec<String>>>;

    fn job(id: &str, status: &str) -> Value {
        json!({
            "id": id, "user": "alice", "name": "n", "status": status, "req_cpus": 1,
            "req_gpus": 0, "req_mem_mb": 1, "priority": 50,
            "submitted_at": "2026-05-01T12:00:00Z", "started_at": null, "finished_at": null,
            "exit_code": null, "log_stdout": null, "log_stderr": null, "workdir": null,
        })
    }

    /// Answers like the daemon; `fail_state` makes the jobs of that state answer 500, or names
    /// how the reservations answer: `reservations` with 500, `old server` with 404.
    async fn answer(
        State((seen, fail_state)): State<(Seen, Option<&'static str>)>,
        uri: Uri,
    ) -> (StatusCode, axum::Json<Value>) {
        let query = uri.query().unwrap_or("");
        seen.lock().unwrap().push(format!("{}?{query}", uri.path()));
        if uri.path() == "/resources" {
            let body = json!({
                "total_cpus": 8, "total_gpus": 2, "total_mem_mb": 1024, "max_walltime_sec": null,
                "gpu_ids": [0, 1], "used_cpus": 1, "used_gpus": 0, "used_mem_mb": 1,
            });
            return (StatusCode::OK, axum::Json(body));
        }
        if uri.path() == "/reservations" {
            return match fail_state {
                Some("old server") => (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"detail": "Not Found"})),
                ),
                Some("reservations") => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(json!({"detail": "boom"})),
                ),
                _ => (
                    StatusCode::OK,
                    axum::Json(json!({
                        "reservations": [{
                            "name": "lab", "owner": "bob", "members": ["alice"],
                            "gpu_ids": [1], "cpu_ids": [4, 5, 6, 7], "mem_mb": 512,
                            "status": "active", "created_at": "2026-05-01T12:00:00Z",
                            "activated_at": "2026-05-01T12:00:00Z",
                            "expires_at": "2026-05-08T12:00:00Z", "duration_sec": null,
                            "used_gpus": 0, "used_cpus": 0, "used_mem_mb": 0,
                            "free_gpu_ids": [1],
                        }],
                        "mode": "admin",
                    })),
                ),
            };
        }
        let state = query
            .split('&')
            .find_map(|p| p.strip_prefix("state="))
            .unwrap_or("");
        if fail_state == Some(state) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"detail": "boom"})),
            );
        }
        let (jobs, total) = match state {
            "running%2Ccancelling" | "running,cancelling" => {
                (vec![job("r1", "running"), job("r2", "cancelling")], 2)
            }
            "queued" => (vec![job("q1", "queued"), job("q2", "queued")], 87),
            "done%2Cfailed%2Ccancelled" | "done,failed,cancelled" => {
                (vec![job("d1", "done"), job("c1", "cancelled")], 9)
            }
            "done" => (vec![job("x", "done")], 40),
            "failed" => (vec![job("y", "failed")], 7),
            "" => (vec![job("z", "queued")], 500),
            other => panic!("unexpected state {other}"),
        };
        let body = json!({"jobs": jobs, "total": total, "limit": 1, "offset": 0});
        (StatusCode::OK, axum::Json(body))
    }

    async fn serve(fail_state: Option<&'static str>) -> (Client, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let app = Router::new()
            .fallback(answer)
            .with_state((Arc::clone(&seen), fail_state));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = ClientConfig {
            api_url: url,
            token: Some("t".into()),
            token_path: None,
            ca_cert: None,
        };
        (Client::new(config).unwrap(), seen)
    }

    #[tokio::test]
    async fn one_refresh_asks_for_exactly_the_rows_it_shows() {
        let (client, seen) = serve(None).await;
        let fetched = fetch_all(&client).await.unwrap();
        let mut requests = seen.lock().unwrap().clone();
        requests.sort();
        let jobs = |state: &str, sort: &str, limit: u32| {
            let state = if state.is_empty() {
                String::new()
            } else {
                format!("&state={state}")
            };
            format!("/jobs?limit={limit}&offset=0&sort={sort}&all_users=true{state}")
        };
        let mut expected = vec![
            "/resources?".to_owned(),
            "/reservations?".to_owned(),
            jobs("running%2Ccancelling", "submitted", 1000),
            jobs("queued", "submitted", 20),
            jobs("done%2Cfailed%2Ccancelled", "finished", 10),
            jobs("", "submitted", 1),
            jobs("done", "submitted", 1),
            jobs("failed", "submitted", 1),
        ];
        expected.sort();
        assert_eq!(requests, expected);
        assert_eq!(
            fetched.counts,
            Counts {
                total: 500,
                running: 2,
                queued: 87,
                done: 40,
                failed: 7
            }
        );
        let ids: Vec<&str> = fetched.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, ["r1", "r2", "q1", "q2", "d1", "c1"]);
        assert_eq!(fetched.resources.total_cpus, 8);
        let names: Vec<&str> = fetched
            .reservations
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["lab"]);
    }

    #[tokio::test]
    async fn one_failing_request_fails_the_refresh() {
        let (client, _) = serve(Some("failed")).await;
        let error = fetch_all(&client).await.err().expect("must fail");
        assert!(describe(&error).contains("boom"), "{error}");
    }

    /// The reservations fail the refresh like any other request; the screen keeps what it had.
    #[tokio::test]
    async fn failing_reservations_fail_the_refresh() {
        let (client, _) = serve(Some("reservations")).await;
        let error = fetch_all(&client).await.err().expect("must fail");
        assert!(describe(&error).contains("boom"), "{error}");
    }

    /// A server older than reservations answers 404: there are none, and the rest is shown.
    #[tokio::test]
    async fn an_older_server_has_no_reservations() {
        let (client, seen) = serve(Some("old server")).await;
        let fetched = fetch_all(&client).await.unwrap();
        assert_eq!(fetched.reservations, []);
        assert_eq!(fetched.counts.total, 500);
        assert_eq!(fetched.jobs.len(), 6);
        assert!(seen.lock().unwrap().contains(&"/reservations?".to_owned()));
    }

    #[test]
    fn describe_names_the_address_of_a_connection_failure() {
        let error = ClientError::Connect {
            url: "http://h:1".into(),
            reason: "refused".into(),
        };
        assert_eq!(describe(&error), "http://h:1: refused");
    }

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        })
    }

    #[test]
    fn q_and_ctrl_c_quit_other_input_does_not() {
        let (none, ctrl, press) = (
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert!(is_quit(&key(KeyCode::Char('q'), none, press)));
        assert!(is_quit(&key(KeyCode::Char('c'), ctrl, press)));
        assert!(!is_quit(&key(KeyCode::Char('c'), none, press)));
        assert!(!is_quit(&key(KeyCode::Char('x'), none, press)));
        assert!(!is_quit(&key(
            KeyCode::Char('q'),
            none,
            KeyEventKind::Release
        )));
        assert!(!is_quit(&Event::Resize(80, 24)));
    }

    #[tokio::test]
    async fn sigterm_and_sighup_end_the_wait() {
        let mut signals = Signals::new().unwrap();
        for sig in [Sig::SIGTERM, Sig::SIGHUP] {
            raise(sig).unwrap();
            tokio::time::timeout(Duration::from_secs(5), signals.recv())
                .await
                .unwrap_or_else(|_| panic!("{sig} did not end the wait"));
        }
    }
}
