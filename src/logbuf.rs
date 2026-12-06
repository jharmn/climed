//! Logging: human-readable lines to stderr (journald on the device) plus a bounded in-memory
//! buffer of warnings/errors that the main loop ships to MQTT whenever the broker is
//! reachable. Nothing is written to disk, so the read-only root filesystem is never touched.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use tracing::{Event, Level, Subscriber, field::Field};
use tracing_subscriber::{EnvFilter, Layer, layer::Context, prelude::*};

const CAPACITY: usize = 100;

#[derive(Clone, Default)]
pub struct LogBuffer {
    inner: Arc<Mutex<VecDeque<String>>>,
}

impl LogBuffer {
    /// Take everything buffered so far.
    pub fn drain(&self) -> Vec<String> {
        match self.inner.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Put lines back (at the front) after a failed publish.
    pub fn restore(&self, lines: Vec<String>) {
        if let Ok(mut q) = self.inner.lock() {
            for line in lines.into_iter().rev() {
                if q.len() >= CAPACITY {
                    break;
                }
                q.push_front(line);
            }
        }
    }

    fn push(&self, line: String) {
        if let Ok(mut q) = self.inner.lock() {
            if q.len() >= CAPACITY {
                q.pop_front();
            }
            q.push_back(line);
        }
    }
}

/// Install the global subscriber. Level defaults to `info`; override with `RUST_LOG`.
pub fn init() -> LogBuffer {
    let buffer = LogBuffer::default();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                // journald adds its own timestamps; ANSI codes only make sense on a terminal.
                .without_time()
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
                .with_filter(filter),
        )
        .with(BufferLayer(buffer.clone()))
        .init();
    buffer
}

struct BufferLayer(LogBuffer);

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        if level > Level::WARN {
            return;
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut v = Visitor(String::new());
        event.record(&mut v);
        self.0
            .push(format!("{ts} {level} {}:{}", event.metadata().target(), v.0));
    }
}

struct Visitor(String);

impl tracing::field::Visit for Visitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, " {value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            let _ = write!(self.0, " {value}");
        } else {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }
}
