//! Stdio protocol: JSON command lines in, length-prefixed frames out.
//!
//! Frame: 4-byte big-endian payload length, 1-byte kind (`J` JSON, `A` Arrow
//! IPC stream), payload. Stdout carries frames only; logs go to stderr.
//!
//! Concurrency: the caller reads stdin on one thread and calls
//! [`Server::dispatch`] per line. Every request except `cancel` is queued to
//! one worker thread, which runs them in arrival order and owns the session.
//! `cancel` bypasses the queue: it only flips the target request's flag.
//!
//! Environment: `BDFV_CAP_ROWS` overrides [`DEFAULT_CAP_ROWS`]. It exists for
//! tests but is read in every build, so it is a production-visible hook.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use arrow::ipc::writer::StreamWriter;
use serde_json::{json, Value};

use crate::error::ViewerError;
use crate::export::{export_text, export_to_file, ExportOptions, Format};
use crate::filter::{Filter, Op};
use crate::limits::{MAX_FRAME_BYTES, PAGE_BUDGET_BYTES, WORKER_STACK_BYTES};
use crate::reader::panic_message;
use crate::session::Session;
use crate::sort::Dir;

pub use crate::limits::{DEFAULT_CAP_ROWS, LOAD_ALL_BUDGET_ROWS};

/// Writes one frame (`kind` and `payload`) to `out` and flushes.
pub fn write_frame(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    out.write_all(&len.to_be_bytes())?;
    out.write_all(&[kind])?;
    out.write_all(payload)?;
    out.flush()
}

/// Reads one frame. `UnexpectedEof` at a frame boundary means the stream ended.
pub fn read_frame(inp: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    inp.read_exact(&mut head)?;
    let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let mut payload = vec![0u8; len];
    inp.read_exact(&mut payload)?;
    Ok((head[4], payload))
}

fn cap_rows() -> usize {
    std::env::var("BDFV_CAP_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CAP_ROWS)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a handler produces: a JSON reply, plus an optional Arrow frame that
/// must follow it with nothing in between.
struct Reply {
    json: Value,
    arrow: Option<Vec<u8>>,
    close: bool,
}

impl Reply {
    fn ok(id: u64, extra: Value) -> Reply {
        let mut v = json!({"id": id, "ok": true});
        if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
            o.extend(e);
        }
        Reply {
            json: v,
            arrow: None,
            close: false,
        }
    }

    fn err(id: u64, kind: &str, message: String) -> Reply {
        Reply {
            json: json!({"id": id, "ok": false, "error": {"kind": kind, "message": message}}),
            arrow: None,
            close: false,
        }
    }

    fn from_viewer(id: u64, e: ViewerError) -> Reply {
        Reply::err(id, e.kind(), e.to_string())
    }

    /// A progress frame: `{id, progress}`. Its keys never include `offset` or
    /// `rows`, so the plugin cannot take it for a page reply.
    fn progress(id: u64, rows: u64) -> Reply {
        Reply {
            json: json!({"id": id, "progress": rows}),
            arrow: None,
            close: false,
        }
    }
}

/// Shortest gap between two progress frames of one request (at most 10 a second).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

struct Inner<W> {
    out: Mutex<W>,
    /// Request id -> cancel flag, for requests that have not finished.
    flags: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    exit: Box<dyn Fn() + Send + Sync>,
}

impl<W: Write> Inner<W> {
    fn send(&self, reply: &Reply) {
        let mut out = lock(&self.out);
        let payload = reply.json.to_string();
        let mut res = write_frame(&mut *out, b'J', payload.as_bytes());
        if res.is_ok() {
            if let Some(a) = &reply.arrow {
                res = write_frame(&mut *out, b'A', a);
            }
        }
        if let Err(e) = res {
            eprintln!("bdfv-sidecar: write failed: {e}");
        }
    }
}

struct Job {
    id: u64,
    cmd: Value,
    cancel: Arc<AtomicBool>,
}

/// Command dispatcher. Session commands run in arrival order on one worker
/// thread fed by a queue. `cancel` bypasses the queue and only touches the
/// flag map.
pub struct Server<W: Write + Send + 'static> {
    inner: Arc<Inner<W>>,
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    done: Mutex<mpsc::Receiver<()>>,
}

/// How long queued work may keep running after input ends before it is cancelled.
const DRAIN_GRACE: Duration = Duration::from_secs(10);

impl<W: Write + Send + 'static> Server<W> {
    /// `exit` is called after a `close` reply has been written.
    pub fn new(out: W, exit: impl Fn() + Send + Sync + 'static) -> Server<W> {
        let inner = Arc::new(Inner {
            out: Mutex::new(out),
            flags: Mutex::new(HashMap::new()),
            exit: Box::new(exit),
        });
        let (tx, rx) = mpsc::channel::<Job>();
        let w = Arc::clone(&inner);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name("bdfv-worker".into())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                let _done = done_tx; // dropped when the worker ends
                let mut session: Option<Session> = None;
                for job in rx {
                    // The only way a handler reaches the output: rate-limited,
                    // strictly increasing progress frames for its own id.
                    let mut last: Option<(Instant, u64)> = None;
                    let mut progress = |rows: u64| {
                        let now = Instant::now();
                        let due = last.is_none_or(|(t, r)| {
                            rows > r && now.duration_since(t) >= PROGRESS_INTERVAL
                        });
                        if due {
                            last = Some((now, rows));
                            w.send(&Reply::progress(job.id, rows));
                        }
                    };
                    let reply = catch_unwind(AssertUnwindSafe(|| {
                        handle(job.id, &job.cmd, &job.cancel, &mut session, &mut progress)
                    }))
                    .unwrap_or_else(|p| {
                        let msg = panic_message(p.as_ref());
                        Reply::err(job.id, "io", format!("internal error: {msg}"))
                    });
                    lock(&w.flags).remove(&job.id);
                    w.send(&reply);
                    if reply.close {
                        (w.exit)();
                        break;
                    }
                }
            })
            .expect("the OS can start the worker thread");
        Server {
            inner,
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            done: Mutex::new(done_rx),
        }
    }

    /// Sends an id-0 error frame for input that is not a usable command.
    pub fn reject(&self, message: &str) {
        self.inner.send(&Reply::err(0, "io", message.to_string()));
    }

    /// Handles one command line. Returns promptly; work is queued.
    pub fn dispatch(&self, line: &str) {
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return self.reject(&format!("malformed command: {e}")),
        };
        let Some(id) = v.get("id").and_then(Value::as_u64) else {
            return self.reject("command has no numeric id");
        };
        if v.get("cmd").and_then(Value::as_str) == Some("cancel") {
            let target = v.get("target").and_then(Value::as_u64);
            if let Some(flag) = target.and_then(|t| lock(&self.inner.flags).get(&t).cloned()) {
                flag.store(true, Ordering::Relaxed);
            }
            self.inner.send(&Reply::ok(id, json!({})));
            return;
        }
        // Registered here, on the reading thread, so a later cancel always finds it.
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&self.inner.flags).insert(id, cancel.clone());
        let job = Job { id, cmd: v, cancel };
        let sent = lock(&self.tx).as_ref().map(|tx| tx.send(job).is_ok());
        if sent != Some(true) {
            lock(&self.inner.flags).remove(&id);
            self.inner
                .send(&Reply::err(id, "io", "sidecar is shutting down".into()));
        }
    }

    /// Input ended: let queued commands finish and write their replies. If
    /// the worker is still busy after `DRAIN_GRACE`, cancel what is registered
    /// so it ends promptly. Returns once the worker has stopped.
    pub fn finish(&self) {
        drop(lock(&self.tx).take());
        let waited = lock(&self.done).recv_timeout(DRAIN_GRACE);
        if waited == Err(mpsc::RecvTimeoutError::Timeout) {
            for f in lock(&self.inner.flags).values() {
                f.store(true, Ordering::Relaxed);
            }
        }
        if let Some(w) = lock(&self.worker).take() {
            let _ = w.join();
        }
    }
}

/// An optional non-negative integer argument: `Ok(None)` when absent, an error
/// message when present but not an integer that fits.
fn uint_arg(v: &Value, name: &str) -> Result<Option<usize>, String> {
    match v.get(name) {
        None => Ok(None),
        Some(x) => x
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("{name} must be a non-negative integer")),
    }
}

/// Parses the `filters` array of a `filter` command. Strict: every entry is an
/// object with a string `column` and a known `op`; `value` and `value2` are
/// strings or absent/null; `ignore_case` is a boolean or absent; an operator
/// that needs a value must get one; unknown fields are refused.
fn parse_filters(v: &Value) -> Result<Vec<Filter>, String> {
    const FIELDS: [&str; 5] = ["column", "op", "value", "value2", "ignore_case"];
    let Some(list) = v.get("filters").and_then(Value::as_array) else {
        return Err("filter needs a filters array".into());
    };
    if let Some(extra) = v.as_object().and_then(|o| {
        o.keys()
            .find(|k| !["id", "cmd", "filters"].contains(&k.as_str()))
    }) {
        return Err(format!("filter has an unknown field {extra:?}"));
    }
    let mut out = Vec::with_capacity(list.len());
    for (n, f) in list.iter().enumerate() {
        let Some(o) = f.as_object() else {
            return Err(format!("filter {n} must be an object"));
        };
        if let Some(extra) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("filter {n} has an unknown field {extra:?}"));
        }
        let Some(column) = o.get("column").and_then(Value::as_str) else {
            return Err(format!("filter {n} needs a string column"));
        };
        let Some(opname) = o.get("op").and_then(Value::as_str) else {
            return Err(format!("filter {n} needs a string op"));
        };
        let Some(op) = Op::from_wire(opname) else {
            return Err(format!("filter {n} has an unknown op {opname:?}"));
        };
        let text = |name: &str| -> Result<Option<String>, String> {
            match o.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(format!("filter {n} {name} must be a string or null")),
            }
        };
        let value = text("value")?;
        let value2 = text("value2")?;
        let ignore_case = match o.get("ignore_case") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("filter {n} ignore_case must be a boolean")),
        };
        let needs_value = !matches!(op, Op::IsNull | Op::NotNull | Op::IsTrue | Op::IsFalse);
        if needs_value && value.is_none() {
            return Err(format!("filter {n} op {opname:?} needs a value"));
        }
        if op == Op::Between && value2.is_none() {
            return Err(format!("filter {n} op \"between\" needs a value2"));
        }
        out.push(Filter {
            column: column.to_string(),
            op,
            value,
            value2,
            ignore_case,
        });
    }
    Ok(out)
}

/// Refuses fields of `v` outside `allowed`.
fn only_fields(v: &Value, cmd: &str, allowed: &[&str]) -> Result<(), String> {
    match v
        .as_object()
        .and_then(|o| o.keys().find(|k| !allowed.contains(&k.as_str())))
    {
        Some(extra) => Err(format!("{cmd} has an unknown field {extra:?}")),
        None => Ok(()),
    }
}

/// The `format` of an export request.
fn parse_format(v: &Value, cmd: &str) -> Result<Format, String> {
    match v.get("format") {
        Some(Value::String(f)) => {
            Format::from_wire(f).ok_or_else(|| format!("{cmd} has an unknown format {f:?}"))
        }
        _ => Err(format!(
            "{cmd} needs a string format: csv, json, sql_multi or sql_single"
        )),
    }
}

/// Parses the `options` object of an export request. Strict: unknown fields
/// and wrong types are refused; absent fields keep their defaults, except
/// `table_name`, which defaults to the stem of the open file.
fn parse_export_options(v: &Value, source: &Path) -> Result<ExportOptions, String> {
    let mut o = ExportOptions::default();
    if let Some(stem) = source.file_stem().and_then(|s| s.to_str()) {
        o.table_name = stem.to_string();
    }
    let map = match v.get("options") {
        None | Some(Value::Null) => return Ok(o),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("options must be an object".into()),
    };
    for (k, x) in map {
        let flag = || {
            x.as_bool()
                .ok_or_else(|| format!("option {k} must be a boolean"))
        };
        match k.as_str() {
            "header" => o.header = flag()?,
            "row_header" => o.row_header = flag()?,
            "transpose" => o.transpose = flag()?,
            "neutralise_formulas" => o.neutralise_formulas = flag()?,
            "table_name" => {
                o.table_name = x
                    .as_str()
                    .ok_or("option table_name must be a string")?
                    .to_string()
            }
            "rows_per_statement" => {
                o.rows_per_statement = x
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("option rows_per_statement must be a non-negative integer")?
            }
            other => return Err(format!("options has an unknown field {other:?}")),
        }
    }
    Ok(o)
}

fn handle(
    id: u64,
    v: &Value,
    cancel: &AtomicBool,
    guard: &mut Option<Session>,
    progress: &mut dyn FnMut(u64),
) -> Reply {
    let cmd = v.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "open" => {
            let Some(path) = v.get("path").and_then(Value::as_str) else {
                return Reply::err(id, "io", "open needs a path".into());
            };
            *guard = None; // release the previous file first
            match Session::open(Path::new(path), cap_rows(), cancel) {
                Ok(s) => {
                    let i = s.info();
                    *guard = Some(s);
                    let cols: Vec<Value> = i
                        .columns
                        .iter()
                        .map(|(n, t)| json!({"name": n, "type": t}))
                        .collect();
                    Reply::ok(
                        id,
                        json!({"format": i.format, "columns": cols, "rows": i.rows,
                                   "loaded": i.loaded, "matched": i.matched, "capped": i.capped}),
                    )
                }
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "page" => {
            let Some(s) = guard.as_ref() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            let offset = match uint_arg(v, "offset") {
                Ok(o) => o.unwrap_or(0),
                Err(m) => return Reply::err(id, "io", m),
            };
            let limit = match uint_arg(v, "limit") {
                Ok(Some(l)) if l >= 1 => l,
                Ok(_) => return Reply::err(id, "io", "page needs a limit of at least 1".into()),
                Err(m) => return Reply::err(id, "io", m),
            };
            let batch = match s.try_page(offset, limit, PAGE_BUDGET_BYTES) {
                Ok(b) => b,
                Err(e) => return Reply::from_viewer(id, e),
            };
            let mut buf = Vec::new();
            let res = StreamWriter::try_new(&mut buf, &batch.schema()).and_then(|mut w| {
                w.write(&batch)?;
                w.finish()
            });
            match res {
                Ok(()) if buf.len() > MAX_FRAME_BYTES => Reply::err(
                    id,
                    "io",
                    format!(
                        "page is too large to send ({} bytes, limit {MAX_FRAME_BYTES}); ask for fewer rows",
                        buf.len()
                    ),
                ),
                Ok(()) => {
                    let mut r = Reply::ok(id, json!({"offset": offset, "rows": batch.num_rows()}));
                    r.arrow = Some(buf);
                    r
                }
                Err(e) => Reply::err(id, "io", e.to_string()),
            }
        }
        "sort" => {
            let Some(s) = guard.as_mut() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            let col = match v.get("column") {
                None | Some(Value::Null) => None,
                Some(Value::String(c)) => Some(c.as_str()),
                Some(_) => {
                    return Reply::err(id, "io", "sort column must be a string or null".into())
                }
            };
            // The direction matters only with a column, and then it must be explicit.
            let sorting = match col {
                None => None,
                Some(c) => match v.get("dir").and_then(Value::as_str) {
                    Some("asc") => Some((c, Dir::Asc)),
                    Some("desc") => Some((c, Dir::Desc)),
                    _ => {
                        return Reply::err(id, "io", "sort dir must be \"asc\" or \"desc\"".into())
                    }
                },
            };
            match s.sort(sorting) {
                Ok(()) => Reply::ok(id, json!({})),
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "filter" => {
            let Some(s) = guard.as_mut() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            let filters = match parse_filters(v) {
                Ok(f) => f,
                Err(m) => return Reply::err(id, "io", m),
            };
            match s.filter(&filters, cancel) {
                Ok(matched) => {
                    let loaded = s.info().loaded;
                    Reply::ok(id, json!({"matched": matched, "loaded": loaded}))
                }
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "load_all" => {
            let Some(s) = guard.as_mut() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            match s.load_all(LOAD_ALL_BUDGET_ROWS, cancel) {
                Ok(()) => {
                    let i = s.info();
                    Reply::ok(
                        id,
                        json!({"loaded": i.loaded, "matched": i.matched, "capped": i.capped}),
                    )
                }
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "export" => {
            let Some(s) = guard.as_ref() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            let parsed = (|| {
                only_fields(
                    v,
                    "export",
                    &["id", "cmd", "format", "path", "options", "overwrite"],
                )?;
                let format = parse_format(v, "export")?;
                let Some(path) = v.get("path").and_then(Value::as_str) else {
                    return Err("export needs a string path".to_string());
                };
                let overwrite = match v.get("overwrite") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err("export overwrite must be a boolean".into()),
                };
                let opts = parse_export_options(v, s.source_path())?;
                Ok((format, path, overwrite, opts))
            })();
            let (format, path, overwrite, opts) = match parsed {
                Ok(p) => p,
                Err(m) => return Reply::err(id, "io", m),
            };
            match export_to_file(
                s,
                format,
                &opts,
                Path::new(path),
                overwrite,
                id,
                progress,
                cancel,
            ) {
                Ok(r) => Reply::ok(id, json!({"rows_written": r.rows, "bytes": r.bytes})),
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "export_text" => {
            let Some(s) = guard.as_ref() else {
                return Reply::err(id, "io", "no file is open".into());
            };
            let parsed = (|| {
                only_fields(
                    v,
                    "export_text",
                    &["id", "cmd", "format", "options", "max_rows", "max_bytes"],
                )?;
                let format = parse_format(v, "export_text")?;
                let opts = parse_export_options(v, s.source_path())?;
                let max_rows = uint_arg(v, "max_rows")?;
                let max_bytes = uint_arg(v, "max_bytes")?;
                Ok::<_, String>((format, opts, max_rows, max_bytes))
            })();
            let (format, opts, max_rows, max_bytes) = match parsed {
                Ok(p) => p,
                Err(m) => return Reply::err(id, "io", m),
            };
            match export_text(s, format, &opts, max_rows, max_bytes, cancel) {
                Ok((text, truncated)) => {
                    Reply::ok(id, json!({"text": text, "truncated": truncated}))
                }
                Err(e) => Reply::from_viewer(id, e),
            }
        }
        "close" => {
            *guard = None;
            let mut r = Reply::ok(id, json!({}));
            r.close = true;
            r
        }
        other => Reply::err(id, "io", format!("unknown command: {other:?}")),
    }
}
