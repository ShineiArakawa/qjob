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
use qjob_api::job::{JobListQuery, JobResponse};
use qjob_api::resource::ResourceResponse;
use qjob_client::{Client, ClientError};
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

use self::view::{Counts, DashData, MAX_DONE_ROWS, MAX_QUEUE_ROWS};

/// How often the screen is redrawn for the clock and the elapsed times.
const CLOCK_TICK: Duration = Duration::from_secs(1);
/// How often the input thread looks at its stop flag.
const INPUT_POLL: Duration = Duration::from_millis(100);

/// What one refresh brings back.
struct Fetched {
    resources: ResourceResponse,
    jobs: Vec<JobResponse>,
    counts: Counts,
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
        error: None,
        now: Timestamp::now(),
    };
    let mut fetch: Option<Fetch<'_>> = None;
    let mut refresh_tick = interval(refresh);
    refresh_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut clock = interval(CLOCK_TICK);
    loop {
        data.now = Timestamp::now();
        terminal.draw(|frame| view::draw(frame, &data, refresh))?;
        tokio::select! {
            _ = refresh_tick.tick(), if fetch.is_none() => {
                fetch = Some(Box::pin(fetch_all(client)));
            }
            result = async { fetch.as_mut().expect("guarded").await }, if fetch.is_some() => {
                fetch = None;
                match result {
                    Ok(fetched) => {
                        data.resources = Some(fetched.resources);
                        data.jobs = fetched.jobs;
                        data.counts = fetched.counts;
                        data.error = None;
                    }
                    Err(e) => data.error = Some(describe(&e)),
                }
            }
            _ = clock.tick() => {}
            event = input.recv() => match event {
                Some(Ok(event)) if is_quit(&event) => return Ok(()),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e).context("cannot read the keyboard"),
                None => return Ok(()),
            },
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

/// One refresh: the resources, every running job, the first queued jobs, the newest finished
/// jobs, and the counts the statistics need.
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
    let (resources, running, queued, recent, total, done, failed) = tokio::try_join!(
        client.resources(),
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
    })
}
