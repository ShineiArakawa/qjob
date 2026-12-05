//! Records what the code under test logs, for one test only.
//!
//! One subscriber serves the whole test binary as its global default. tracing caches, per log
//! call site and for the whole process, whether anyone listens; a scoped dispatcher per test
//! let a call site first hit by another test be cached as unheard, losing its events. The
//! global subscriber listens to every event at DEBUG and above and hands each to the [`Logs`]
//! whose span ([`Logs::span`]) encloses it; other events are dropped.
//!
//! [`install`] must run before any code under test logs, or a call site hit while it runs may
//! still be cached as unheard: `Logs::default` and `engine_setup::deps`, which every engine
//! test calls before its engine exists, both call it.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Span, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// Name of the span that marks a test's events, and of its key field.
const SPAN: &str = "test_logs";

/// What one test logged.
#[derive(Default)]
struct Records {
    /// Level and message of each event.
    events: Mutex<Vec<(Level, String)>>,
    /// Every field of every event and of every span opened inside the test span.
    written: Mutex<String>,
}

/// The records of every [`Logs`] still alive, by key.
static SINKS: Mutex<Option<HashMap<u64, Weak<Records>>>> = Mutex::new(None);

/// Installs the global subscriber once per test binary; later calls wait until it is in place.
pub fn install() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        tracing::subscriber::set_global_default(Registry::default().with(Router))
            .expect("no other global subscriber in a test binary");
        // A call site registered while the dispatcher was being set saw none.
        tracing::callsite::rebuild_interest_cache();
    });
}

/// The level and message of every event logged inside [`Logs::span`].
#[derive(Clone)]
pub struct Logs {
    key: u64,
    records: Arc<Records>,
}

impl Default for Logs {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        install();
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        let records = Arc::new(Records::default());
        SINKS
            .lock()
            .unwrap()
            .get_or_insert_default()
            .insert(key, Arc::downgrade(&records));
        Self { key, records }
    }
}

impl Logs {
    /// A span whose events, and those of the spans inside it, are recorded here.
    ///
    /// Wrap the future under test in it with `tracing::Instrument`: the span is entered whenever
    /// the future is polled, also when it runs as a spawned task.
    pub fn span(&self) -> Span {
        tracing::info_span!("test_logs", test_logs = self.key)
    }

    /// The messages logged at `level`, oldest first.
    pub fn at(&self, level: Level) -> Vec<String> {
        self.records
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(at, _)| *at == level)
            .map(|(_, message)| message.clone())
            .collect()
    }

    /// Every field of the events and of the spans inside [`Logs::span`], as `name=value` lines.
    pub fn written(&self) -> String {
        self.records.written.lock().unwrap().clone()
    }
}

/// The records of one [`Logs`], kept in the extensions of its span.
struct Sink(Arc<Records>);

/// Routes events to the [`Logs`] of the enclosing test span.
struct Router;

impl<S> Layer<S> for Router
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if *metadata.level() <= Level::DEBUG {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>, _: Context<'_, S>) -> bool {
        *metadata.level() <= Level::DEBUG
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::DEBUG)
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if attrs.metadata().name() != SPAN {
            let sink = ctx.span_scope(id).and_then(|mut scope| {
                scope.find_map(|span| span.extensions().get::<Sink>().map(|sink| sink.0.clone()))
            });
            if let Some(records) = sink {
                let mut fields = Fields::default();
                attrs.record(&mut fields);
                records.written.lock().unwrap().push_str(&fields.0);
            }
            return;
        }
        let mut key = Key::default();
        attrs.record(&mut key);
        let records = key.0.and_then(|key| {
            SINKS
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|sinks| sinks.get(&key))
                .and_then(Weak::upgrade)
        });
        if let (Some(records), Some(span)) = (records, ctx.span(id)) {
            span.extensions_mut().insert(Sink(records));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let Some(records) = ctx.event_scope(event).and_then(|mut scope| {
            scope.find_map(|span| span.extensions().get::<Sink>().map(|sink| sink.0.clone()))
        }) else {
            return;
        };
        let mut message = Message::default();
        event.record(&mut message);
        let mut fields = Fields::default();
        event.record(&mut fields);
        records.written.lock().unwrap().push_str(&fields.0);
        records
            .events
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message.0));
    }
}

/// Every field, as `name=value` lines.
#[derive(Default)]
struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = writeln!(self.0, "{}={value:?}", field.name());
    }
}

/// The key field of a test span.
#[derive(Default)]
struct Key(Option<u64>);

impl Visit for Key {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == SPAN {
            self.0 = Some(value);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}
}

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}
