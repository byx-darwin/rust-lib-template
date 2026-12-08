//! Size-limited local JSONL files for one running serve process.

mod storage;

use std::{
    collections::VecDeque,
    env,
    io::{self, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use laravel::config::{Config, Env, logging::LogLevel};
use serde_json::{Map, Value, json};
use tracing_subscriber::EnvFilter;

use self::storage::Storage;

#[cfg(test)]
mod tests;

const MAX_LINES: usize = 1024;
const MAX_QUEUE_BYTES: usize = 8 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(5);
static SINK: OnceLock<Arc<Queue>> = OnceLock::new();

const ENABLED: &str = "APP_LOG_BOUNDED_FILE";
const FILE_LEVEL: &str = "APP_LOG_FILE_LEVEL";

fn enabled(raw: String) -> Result<bool> {
    // Parse a private copy: Laravel accumulates invalid typed reads in its
    // Env and otherwise turns a file-only setting into a global boot error.
    Env::from_iter([(ENABLED, raw)])
        .get::<bool>(ENABLED)
        .ok_or_else(|| anyhow::anyhow!("invalid APP_LOG_BOUNDED_FILE boolean"))
}

fn file_level(raw: String) -> Result<LogLevel> {
    let value = Env::from_iter([(FILE_LEVEL, raw)])
        .get::<String>(FILE_LEVEL)
        .filter(|v| v.split(',').any(|d| !d.trim().is_empty()))
        .context("APP_LOG_FILE_LEVEL must contain a log level")?;
    value.parse().context("invalid APP_LOG_FILE_LEVEL")
}

/// Register a usable per-layer filter from Laravel's merged environment.
/// Only serve diagnoses file settings, once Laravel has selected the command.
pub(crate) fn filter(env: &Env) -> Option<EnvFilter> {
    if !enabled(env.get::<String>(ENABLED)?).ok()? {
        return None;
    }
    let value = [FILE_LEVEL, "RUST_LOG", "LOG_LEVEL"]
        .into_iter()
        .find_map(|key| env.get::<String>(key))
        .unwrap_or_else(|| "info".to_owned());
    file_level(value).ok().map(|level| level.filter())
}

fn setting(name: &str) -> Result<Option<String>> {
    env::var_os(name)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid {name}"))
        })
        .transpose()
}

fn quota(name: &str, default: u64) -> Result<u64> {
    setting(name)?.map_or(Ok(default), |value| {
        value.parse().with_context(|| format!("invalid {name}"))
    })
}

/// Called only by serve, after Laravel has loaded .env. The worker owns the lock.
pub(crate) fn start(config: &Config) -> Result<Option<Guard>> {
    let Some(flag) = setting(ENABLED)? else {
        return Ok(None);
    };
    if !enabled(flag)? {
        return Ok(None);
    }
    if let Some(level) = setting(FILE_LEVEL)? {
        file_level(level)?;
    }
    let instance = setting("APP_LOG_FILE_INSTANCE")?.unwrap_or_else(|| "default".into());
    ensure!(
        !instance.is_empty()
            && instance.len() <= 128
            && instance
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
        "APP_LOG_FILE_INSTANCE must be a single ASCII name (letters, digits, '_' or '-')"
    );
    let maximum = quota("APP_LOG_FILE_MAX_BYTES", 100 * 1024 * 1024)?;
    let total = quota("APP_LOG_FILE_TOTAL_BYTES", 1024 * 1024 * 1024)?;
    ensure!(
        maximum >= 4096,
        "APP_LOG_FILE_MAX_BYTES must be at least 4096"
    );
    ensure!(
        total >= maximum,
        "APP_LOG_FILE_TOTAL_BYTES must cover APP_LOG_FILE_MAX_BYTES"
    );

    let storage = Storage::open(&config.app.base_path, &instance, maximum, total)?;
    let limit = usize::try_from(maximum)
        .unwrap_or(usize::MAX)
        .min(MAX_LINE_BYTES);
    let queue = Arc::new(Queue::new(limit)?);
    let guard = Guard::spawn(queue.clone(), move |queue| storage_writer(storage, queue))?;
    SINK.set(queue)
        .map_err(|_| anyhow::anyhow!("bounded file writer already activated"))?;
    Ok(Some(guard))
}

fn storage_writer(mut storage: Storage, queue: &Queue) {
    while let Some(line) = queue.next() {
        let result = storage.append(&line);
        queue.finished(line.len(), result.is_err());
    }
}

pub(crate) fn is_active() -> bool {
    SINK.get().is_some()
}

/// The caller supplies the common bounded and redacted event projection.
pub(crate) fn record(event: &Value) {
    if let Some(queue) = SINK.get() {
        queue.push(encode(event, queue.line_limit));
    }
}

struct LimitedLine {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for LimitedLine {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.limit - self.bytes.len() {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_line(value: &Value, limit: usize) -> Option<Vec<u8>> {
    let mut line = LimitedLine {
        bytes: Vec::new(),
        limit: limit.checked_sub(1)?,
    };
    serde_json::to_writer(&mut line, value).ok()?;
    line.bytes.push(b'\n');
    Some(line.bytes)
}

fn prefix(s: &str, bytes: usize) -> &str {
    s.get(..s.floor_char_boundary(bytes.min(s.len())))
        .unwrap_or_default()
}

fn encode(event: &Value, limit: usize) -> Vec<u8> {
    if let Some(line) = json_line(event, limit) {
        return line;
    }
    let text = |name: &str| event.get(name).and_then(Value::as_str).unwrap_or_default();
    let mut fields = Map::from_iter([
        ("timestamp".into(), json!(prefix(text("timestamp"), 40))),
        ("level".into(), json!(prefix(text("level"), 8))),
        ("target".into(), json!(prefix(text("target"), 128))),
        ("message".into(), json!("")),
        ("truncated".into(), json!(true)),
    ]);
    for (key, length) in [("trace_id", 32), ("span_id", 16)] {
        if text(key).len() == length {
            fields.insert(key.into(), json!(text(key)));
        }
    }
    let mut small = Value::Object(fields);
    // Count JSON escapes before cloning or serializing the bounded prefix.
    let head = json_line(&small, limit).unwrap_or_default();
    let allowance = limit - head.len();
    let message = text("message");
    let mut needed = 0;
    let end = message
        .char_indices()
        .find_map(|(offset, ch)| {
            needed += match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            (needed > allowance).then_some(offset)
        })
        .unwrap_or(message.len());
    if let Some(field) = small.get_mut("message") {
        *field = Value::String(prefix(message, end).to_owned());
    }
    // head fits by construction (4 KiB deployment minimum and bounded fields).
    json_line(&small, limit).unwrap_or(head)
}

#[derive(Default)]
struct State {
    lines: VecDeque<Vec<u8>>,
    // Include the line currently being written.
    pending: usize,
    bytes: usize,
    closed: bool,
    overflow: Losses,
    failures: Losses,
}

#[derive(Default)]
struct Losses {
    count: u64,
    reported: Option<Instant>,
}

impl Losses {
    fn note(&mut self, diagnostics: &mpsc::SyncSender<Notice>, reason: &'static str) {
        self.count = self.count.saturating_add(1);
        if self
            .reported
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
        {
            self.reported = Some(Instant::now());
            if diagnostics
                .try_send(Notice::Loss(reason, self.count))
                .is_ok()
            {
                self.count = 0;
            }
        }
    }
}

// stderr can be a full pipe. Only this reporter ever waits for it.
enum Notice {
    Loss(&'static str, u64),
    Close {
        pending: Option<usize>,
        full: u64,
        errors: u64,
        done: mpsc::Sender<()>,
    },
}

fn report(receiver: &mpsc::Receiver<Notice>) {
    while let Ok(notice) = receiver.recv() {
        match notice {
            Notice::Loss(reason, count) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "bounded file {reason}: {count} records dropped"
                );
            }
            Notice::Close {
                pending,
                full,
                errors,
                done,
            } => {
                if let Some(n) = pending {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "bounded file shutdown timed out: up to {n} pending records may be lost"
                    );
                }
                if full != 0 || errors != 0 {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "bounded file shutdown: additional dropped records: queue full={full}, \
                         file errors={errors}"
                    );
                }
                let _ = done.send(());
                return;
            }
        }
    }
}

struct Queue {
    state: Mutex<State>,
    available: Condvar,
    line_limit: usize,
    diagnostics: mpsc::SyncSender<Notice>,
}

impl Queue {
    fn new(line_limit: usize) -> io::Result<Self> {
        let (diagnostics, receiver) = mpsc::sync_channel(8);
        thread::Builder::new()
            .name("bounded-file-diagnostics".into())
            .spawn(move || report(&receiver))?;
        Ok(Self {
            state: Mutex::default(),
            available: Condvar::new(),
            line_limit,
            diagnostics,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, line: Vec<u8>) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        if state.pending >= MAX_LINES || line.len() > MAX_QUEUE_BYTES - state.bytes {
            state.overflow.note(&self.diagnostics, "queue full");
            return;
        }
        state.bytes += line.len();
        state.pending += 1;
        state.lines.push_back(line);
        self.available.notify_one();
    }

    fn next(&self) -> Option<Vec<u8>> {
        let mut state = self
            .available
            .wait_while(self.lock(), |s| !s.closed && s.lines.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        state.lines.pop_front()
    }

    fn finished(&self, bytes: usize, failed: bool) {
        let mut state = self.lock();
        state.pending -= 1;
        state.bytes -= bytes;
        if failed {
            state.failures.note(
                &self.diagnostics,
                "write/recovery failed (check space and permissions)",
            );
        }
    }
}

pub(crate) struct Guard {
    queue: Arc<Queue>,
    done: mpsc::Receiver<()>,
}

impl Guard {
    fn spawn(queue: Arc<Queue>, worker: impl FnOnce(&Queue) + Send + 'static) -> Result<Self> {
        let (done, receiver) = mpsc::channel();
        let thread_queue = queue.clone();
        thread::Builder::new()
            .name("bounded-log-file".into())
            .spawn(move || {
                worker(&thread_queue);
                let _ = done.send(());
            })?;
        Ok(Self {
            queue,
            done: receiver,
        })
    }

    fn close(&self, budget: Duration) {
        let start = Instant::now();
        self.queue.lock().closed = true;
        self.queue.available.notify_one();
        // Reserve a brief slice of the same deadline to deliver a final notice
        // when stderr is writable, including after a file write timeout.
        let reserve = (budget / 10).min(Duration::from_millis(50));
        let timeout = self.done.recv_timeout(budget.saturating_sub(reserve))
            == Err(mpsc::RecvTimeoutError::Timeout);
        let mut state = self.queue.lock();
        let (done, ack) = mpsc::channel();
        let notice = Notice::Close {
            pending: timeout.then_some(state.pending),
            full: std::mem::take(&mut state.overflow.count),
            errors: std::mem::take(&mut state.failures.count),
            done,
        };
        drop(state);
        if self.queue.diagnostics.try_send(notice).is_ok() {
            let _ = ack.recv_timeout(budget.saturating_sub(start.elapsed()));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.close(SHUTDOWN_BUDGET);
    }
}
