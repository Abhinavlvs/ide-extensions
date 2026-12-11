//! Large-file acceptance. Every test here is `#[ignore]`: they generate files
//! of millions of rows and take a while. Run them with
//!
//!   cargo test --release --test large -- --ignored --nocapture
//!
//! The heavy tests take a process-wide lock (`serial()`), so they run one at a
//! time whatever `--test-threads` says and cannot disturb each other's timings.
//! `measure_report` and `measure_load_all_repeats` print the numbers for
//! docs/large-files.md and only run their body when `BDFV_MEASURE=1`; otherwise
//! they print "skipped" and return, so the acceptance command stays short.
//!
//! The sidecar runs as a child process speaking the real stdio protocol, so
//! the memory figure is the sidecar's own. Peak RSS is the kernel's high-water
//! mark, not a sample: on Linux `VmHWM` from /proc/<pid>/status (read before the
//! process exits); on macOS the "maximum resident set size" that
//! `/usr/bin/time -l` prints for the child it ran (bytes). The current RSS
//! shown next to it comes from `ps -o rss= -p <pid>`.
//!
//! Generated files go to `$BDFV_LARGE_DIR`, or the system temp dir, and are
//! deleted at the end of each test.

use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use arrow::ipc::reader::StreamReader;
use bdfv_sidecar::protocol::read_frame;
use bdfv_sidecar::session::Session;
use serde_json::{json, Value};

const MB: u64 = 1024 * 1024;

static HEAVY: Mutex<()> = Mutex::new(());

/// Held for the whole of a heavy test.
fn serial() -> MutexGuard<'static, ()> {
    HEAVY.lock().unwrap_or_else(|p| p.into_inner())
}

fn measuring() -> bool {
    let on = std::env::var("BDFV_MEASURE").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDFV_MEASURE=1 to run this report");
    }
    on
}

fn work_dir() -> PathBuf {
    std::env::var_os("BDFV_LARGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// A generated file that is removed on drop.
struct Generated(PathBuf);
impl Drop for Generated {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn generate(flag: &str, name: &str, rows: u64) -> Generated {
    let path = work_dir().join(format!("bdfv-{}-{name}", std::process::id()));
    let t = Instant::now();
    let st = Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .args([flag, path.to_str().unwrap(), "--rows", &rows.to_string()])
        .status()
        .expect("run gen_fixtures");
    assert!(st.success(), "gen_fixtures failed");
    eprintln!("generated {name} ({rows} rows) in {:.1?}", t.elapsed());
    Generated(path)
}

fn rss_kb(pid: u32) -> Option<u64> {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn linux_hwm_kb(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let l = s.lines().find(|l| l.starts_with("VmHWM:"))?;
    l.split_whitespace().nth(1)?.parse().ok()
}

/// The sidecar as a child process.
struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    out: BufReader<ChildStdout>,
    next_id: u64,
    /// The sidecar's pid (on macOS `child` is `/usr/bin/time`, which runs it).
    pid: u32,
    time_wrapped: bool,
}

impl Proc {
    fn spawn(cap: Option<usize>) -> Proc {
        let time_wrapped = cfg!(target_os = "macos");
        let mut cmd = if time_wrapped {
            let mut c = Command::new("/usr/bin/time");
            c.arg("-l").arg(env!("CARGO_BIN_EXE_bdfv-sidecar"));
            c
        } else {
            Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"))
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if time_wrapped {
                Stdio::piped()
            } else {
                Stdio::inherit()
            });
        if let Some(c) = cap {
            cmd.env("BDFV_CAP_ROWS", c.to_string());
        }
        let mut child = cmd.spawn().expect("spawn sidecar");
        let stdin = child.stdin.take();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut p = Proc {
            pid: child.id(),
            child,
            stdin,
            out,
            next_id: 1,
            time_wrapped,
        };
        if time_wrapped {
            // The sidecar is time's only child.
            let t = Instant::now();
            loop {
                let o = Command::new("pgrep")
                    .args(["-P", &p.child.id().to_string()])
                    .output()
                    .unwrap();
                if let Ok(pid) = String::from_utf8_lossy(&o.stdout).trim().parse() {
                    p.pid = pid;
                    break;
                }
                assert!(
                    t.elapsed() < Duration::from_secs(5),
                    "sidecar did not start"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        p
    }

    fn send(&mut self, mut cmd: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        cmd["id"] = json!(id);
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{cmd}").unwrap();
        stdin.flush().unwrap();
        id
    }

    /// Reads frames until the reply to `id`; returns it with any Arrow bytes.
    fn recv(&mut self, id: u64) -> (Value, Option<Vec<u8>>) {
        loop {
            let (kind, payload) = read_frame(&mut self.out).expect("frame");
            assert_eq!(kind, b'J');
            let v: Value = serde_json::from_slice(&payload).unwrap();
            if v["id"].as_u64() != Some(id) {
                continue;
            }
            let arrow = (v["ok"] == true && v.get("offset").is_some()).then(|| {
                let (k, a) = read_frame(&mut self.out).expect("arrow frame");
                assert_eq!(k, b'A');
                a
            });
            return (v, arrow);
        }
    }

    fn call(&mut self, cmd: Value) -> (Value, Option<Vec<u8>>, Duration) {
        let t = Instant::now();
        let id = self.send(cmd);
        let (v, a) = self.recv(id);
        (v, a, t.elapsed())
    }

    fn rss_mb_now(&self) -> u64 {
        rss_kb(self.pid).unwrap_or(0) * 1024 / MB
    }

    /// Ends the sidecar (closing stdin) and returns its peak RSS in MB.
    fn finish_peak_mb(mut self) -> u64 {
        let hwm = linux_hwm_kb(self.pid); // must be read while it is alive
        self.stdin = None;
        let mut err = String::new();
        if self.time_wrapped {
            if let Some(mut e) = self.child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
        }
        let _ = self.child.wait();
        if let Some(kb) = hwm {
            return kb * 1024 / MB;
        }
        // `/usr/bin/time -l`: "  123456789  maximum resident set size" (bytes).
        err.lines()
            .find(|l| l.contains("maximum resident set size"))
            .and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok())
            .map(|b| b / MB)
            .expect("no peak RSS available on this platform")
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn open(p: &mut Proc, path: &Path) -> (Value, Duration) {
    let (v, _, d) = p.call(json!({"cmd": "open", "path": path.to_str().unwrap()}));
    assert_eq!(v["ok"], true, "open failed: {v}");
    (v, d)
}

fn page(p: &mut Proc, offset: u64, limit: u64) -> (u64, Duration) {
    let (v, a, d) = p.call(json!({"cmd": "page", "offset": offset, "limit": limit}));
    assert_eq!(v["ok"], true, "page failed: {v}");
    let rows = StreamReader::try_new(std::io::Cursor::new(a.unwrap()), None)
        .unwrap()
        .map(|b| b.unwrap().num_rows() as u64)
        .sum();
    (rows, d)
}

#[test]
#[ignore = "generates a 10M-row file; run with --ignored"]
fn ten_million_rows_open_within_budget() {
    let _g = serial();
    let file = generate("--large", "ten-million.parquet", 10_000_000);
    let mut p = Proc::spawn(None);
    let (info, open_time) = open(&mut p, &file.0);
    eprintln!("open: {open_time:.2?}, reply {info}");
    assert_eq!(info["rows"], 10_000_000);
    assert_eq!(info["loaded"], 2_000_000);
    assert_eq!(info["capped"], true);
    assert!(
        open_time < Duration::from_secs(10),
        "open took {open_time:?}"
    );

    // A late offset inside the loaded rows.
    let (rows, page_time) = page(&mut p, 1_999_900, 100);
    eprintln!("late page: {page_time:.2?}");
    assert_eq!(rows, 100);
    assert!(
        page_time < Duration::from_secs(1),
        "page took {page_time:?}"
    );

    let peak = p.finish_peak_mb();
    eprintln!("peak RSS: {peak} MB");
    assert!(peak < 1536, "peak RSS {peak} MB is over 1.5 GB");
}

/// Linear-time guard for Avro: loading is sequential, so 2M rows must cost
/// about twice 1M rows. A quadratic loader fails the ratio by a wide margin
/// (about 4x for a doubling). Both load paths are checked: `Session::open` at
/// the cap, and `load_all` continuing from a small open. Each timing is the
/// best of 3, and the divisor is floored at 100 ms so noise on a fast machine
/// cannot fail the ratio.
#[test]
#[ignore = "generates 1M and 2M-row Avro files; run with --ignored"]
fn avro_load_at_cap_is_linear() {
    let _g = serial();
    let a1 = generate("--large-avro", "one-million.avro", 1_000_000);
    let a2 = generate("--large-avro", "two-million.avro", 2_000_000);
    let never = AtomicBool::new(false);
    let best = |f: &dyn Fn() -> Duration| (0..3).map(|_| f()).min().unwrap();
    let ratio = |t1: Duration, t2: Duration| t2.as_secs_f64() / t1.as_secs_f64().max(0.1);

    // open at the cap
    let time_open = |path: &Path, cap: usize| {
        best(&|| {
            let t = Instant::now();
            let s = Session::open(path, cap, &never).unwrap();
            let d = t.elapsed();
            assert_eq!(s.info().loaded, cap);
            d
        })
    };
    let (t1, t2) = (time_open(&a1.0, 1_000_000), time_open(&a2.0, 2_000_000));
    eprintln!("avro open load: 1M {t1:.2?}, 2M {t2:.2?}");
    assert!(t1 < Duration::from_secs(20), "1M rows took {t1:?}");
    assert!(
        ratio(t1, t2) < 3.0,
        "open: time(2M)/time(1M) = {:.2}",
        ratio(t1, t2)
    );

    // load_all continuing a small open
    let time_load_all = |path: &Path, rows: usize| {
        best(&|| {
            let mut s = Session::open(path, 1000, &never).unwrap();
            let t = Instant::now();
            s.load_all(rows, &never).unwrap();
            let d = t.elapsed();
            assert_eq!(s.info().loaded, rows);
            d
        })
    };
    let (l1, l2) = (
        time_load_all(&a1.0, 1_000_000),
        time_load_all(&a2.0, 2_000_000),
    );
    eprintln!("avro load_all: 1M {l1:.2?}, 2M {l2:.2?}");
    assert!(l1 < Duration::from_secs(20), "load_all of 1M took {l1:?}");
    assert!(
        ratio(l1, l2) < 3.0,
        "load_all: time(2M)/time(1M) = {:.2}",
        ratio(l1, l2)
    );
}

/// Cancelling an open of a big Avro file returns promptly.
#[test]
#[ignore = "generates a 5M-row Avro file; run with --ignored"]
fn avro_cancel_during_open_is_prompt() {
    let _g = serial();
    let a = generate("--large-avro", "cancel.avro", 5_000_000);
    let mut p = Proc::spawn(Some(5_000_000));
    let t = Instant::now();
    let id = p.send(json!({"cmd": "open", "path": a.0.to_str().unwrap()}));
    std::thread::sleep(Duration::from_millis(500));
    let cancel_sent = Instant::now();
    p.send(json!({"cmd": "cancel", "target": id}));
    let (v, _) = p.recv(id);
    let latency = cancel_sent.elapsed();
    eprintln!(
        "avro cancel latency {latency:.2?} (open ran {:.2?}) reply {v}",
        t.elapsed()
    );
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["kind"], "cancelled");
    assert!(latency < Duration::from_secs(1));
}

/// Prints the numbers quoted in docs/large-files.md. Asserts nothing.
#[test]
#[ignore = "prints the documented numbers; needs BDFV_MEASURE=1"]
fn measure_report() {
    if !measuring() {
        return;
    }
    let _g = serial();
    let pq = generate("--large", "measure.parquet", 10_000_000);
    println!("| measurement | result |");
    println!("|---|---|");

    // Avro at the default cap (2M of 5M rows), sequential load.
    {
        let av = generate("--large-avro", "measure.avro", 5_000_000);
        let mut p = Proc::spawn(None);
        let (info, d) = open(&mut p, &av.0);
        println!(
            "| avro 5M, open at 2M cap (loaded {}) | {d:.2?}; current RSS {} MB |",
            info["loaded"],
            p.rss_mb_now()
        );
        let (_, d) = page(&mut p, 1_999_900, 100);
        println!("| avro page(1999900, 100) | {d:.2?} |");
        let (v, _, d) = p.call(json!({"cmd": "load_all"}));
        println!(
            "| avro load_all to 5M (loaded {}) | {d:.2?}; peak RSS {} MB |",
            v["loaded"],
            p.finish_peak_mb()
        );
    }

    // Open, late page, RSS.
    {
        let mut p = Proc::spawn(None);
        let (_, d) = open(&mut p, &pq.0);
        println!("| parquet 10M, open at 2M cap | {d:.2?} |");
        println!("| current RSS after open | {} MB |", p.rss_mb_now());
        let (_, d) = page(&mut p, 1_999_900, 100);
        println!("| page(1999900, 100) | {d:.2?} |");
        let (_, d) = page(&mut p, 0, 100);
        println!("| page(0, 100) | {d:.2?} |");
        println!(
            "| peak RSS, open then two pages | {} MB |",
            p.finish_peak_mb()
        );
    }

    // Sorts at the cap, one fresh process each.
    for col in ["id", "name", "ts", "maybe", "rnd", "tag"] {
        let mut p = Proc::spawn(None);
        open(&mut p, &pq.0);
        let before = p.rss_mb_now();
        let (v, _, d) = p.call(json!({"cmd": "sort", "column": col, "dir": "desc"}));
        assert_eq!(v["ok"], true);
        let (_, pd) = page(&mut p, 0, 100);
        println!(
            "| sort desc by {col} (2M rows) | {d:.2?}; peak RSS {} MB (RSS before sort {before} MB); first page after {pd:.2?} |",
            p.finish_peak_mb()
        );
    }

    // load_all to the 10M budget, unsorted and sorted by name.
    for sort in [false, true] {
        let mut p = Proc::spawn(None);
        open(&mut p, &pq.0);
        if sort {
            p.call(json!({"cmd": "sort", "column": "name", "dir": "asc"}));
        }
        let (v, _, d) = p.call(json!({"cmd": "load_all"}));
        assert_eq!(v["ok"], true, "{v}");
        println!(
            "| load_all to 10M{} | {d:.2?}; loaded {}; peak RSS {} MB |",
            if sort {
                " with sort by name active"
            } else {
                ""
            },
            v["loaded"],
            p.finish_peak_mb()
        );
    }

    // Cancel latency during open.
    {
        let mut p = Proc::spawn(Some(10_000_000));
        let id = p.send(json!({"cmd": "open", "path": pq.0.to_str().unwrap()}));
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        p.send(json!({"cmd": "cancel", "target": id}));
        let (v, _) = p.recv(id);
        println!(
            "| cancel during parquet open | {:.2?} (reply {}) |",
            t.elapsed(),
            v["error"]["kind"]
        );
    }
    // Cancel latency during sort (load_all re-sorts; sort itself has no cancel point).
    {
        let mut p = Proc::spawn(None);
        open(&mut p, &pq.0);
        p.call(json!({"cmd": "sort", "column": "name", "dir": "asc"}));
        let id = p.send(json!({"cmd": "load_all"}));
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        p.send(json!({"cmd": "cancel", "target": id}));
        let (v, _) = p.recv(id);
        println!(
            "| cancel during load_all with sort active | {:.2?} (reply {}) |",
            t.elapsed(),
            v["error"]["kind"]
        );
        // A plain sort cancelled right after it starts.
        let mut p = Proc::spawn(None);
        open(&mut p, &pq.0);
        let id = p.send(json!({"cmd": "sort", "column": "name", "dir": "asc"}));
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        p.send(json!({"cmd": "cancel", "target": id}));
        let (v, _) = p.recv(id);
        println!(
            "| cancel during sort (sent 100 ms after start) | {:.2?} (reply ok={}) |",
            t.elapsed(),
            v["ok"]
        );
    }
}

/// `load_all` to the 10M budget, repeated, each run in a fresh sidecar, with
/// and without a sort on `name` active. Prints time and peak RSS per run.
/// Repeat count: `BDFV_REPEATS` (default 5).
#[test]
#[ignore = "prints repeated load_all numbers; needs BDFV_MEASURE=1"]
fn measure_load_all_repeats() {
    if !measuring() {
        return;
    }
    let _g = serial();
    let n: usize = std::env::var("BDFV_REPEATS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let pq = generate("--large", "repeats.parquet", 10_000_000);
    for sort in [false, true] {
        for run in 1..=n {
            let mut p = Proc::spawn(None);
            open(&mut p, &pq.0);
            if sort {
                p.call(json!({"cmd": "sort", "column": "name", "dir": "asc"}));
            }
            let (v, _, d) = p.call(json!({"cmd": "load_all"}));
            assert_eq!(v["ok"], true, "{v}");
            println!(
                "REPEAT sort={sort} run={run} time_ms={} peak_mb={}",
                d.as_millis(),
                p.finish_peak_mb()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Task 14: wide rows, one huge cell, the sort-at-cap and load_all budgets.
// Same rules as above: `#[ignore]`, serialised, files deleted at the end.
// Numbers are printed with `--nocapture` and recorded in docs/testing.md.

const WIDE_COLUMNS: usize = 500;
const WIDE_ROWS: i64 = 100_000;
/// One cell of this many bytes in the huge-cell file.
const HUGE_CELL_BYTES: usize = 64 * 1024 * 1024;

/// 500 columns cycling Int64, Utf8, Float64 and a nullable Int32, in row groups of 10,000 rows.
fn write_wide(path: &Path, rows: i64) {
    use arrow::array::{ArrayRef, Float64Array, Int32Array, Int64Array, RecordBatch, StringArray};
    use arrow::datatypes::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;
    use parquet::basic::Compression;
    use parquet::file::properties::WriterProperties;
    use std::sync::Arc;

    let kind = |c: usize| match c % 4 {
        0 => DataType::Int64,
        1 => DataType::Utf8,
        2 => DataType::Float64,
        _ => DataType::Int32,
    };
    let schema = Arc::new(Schema::new(
        (0..WIDE_COLUMNS)
            .map(|c| Field::new(format!("c{c:03}"), kind(c), c % 4 == 3))
            .collect::<Vec<_>>(),
    ));
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut w = ArrowWriter::try_new(
        std::fs::File::create(path).unwrap(),
        schema.clone(),
        Some(props),
    )
    .unwrap();
    let mut start = 0i64;
    while start < rows {
        let n = 10_000.min(rows - start);
        let cols: Vec<ArrayRef> = (0..WIDE_COLUMNS)
            .map(|c| -> ArrayRef {
                let r = start..start + n;
                match c % 4 {
                    0 => Arc::new(Int64Array::from_iter_values(
                        r.map(|i| i * (c as i64 + 1) % 9973),
                    )),
                    1 => Arc::new(StringArray::from_iter_values(
                        r.map(|i| format!("s{c}-{}", i % 1013)),
                    )),
                    2 => Arc::new(Float64Array::from_iter_values(
                        r.map(|i| (i % 997) as f64 / (c as f64 + 1.0)),
                    )),
                    _ => Arc::new(Int32Array::from_iter(
                        r.map(|i| (i % 7 != 0).then_some((i % 101) as i32)),
                    )),
                }
            })
            .collect();
        w.write(&RecordBatch::try_new(schema.clone(), cols).unwrap())
            .unwrap();
        w.flush().unwrap();
        start += n;
    }
    w.close().unwrap();
}

/// 1,000 rows; row 500 of `big` is a `HUGE_CELL_BYTES` string of multi-byte text.
fn write_huge_cell(path: &Path) {
    use arrow::array::{Int64Array, RecordBatch, StringArray};
    use arrow::datatypes::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;

    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("big", DataType::Utf8, false),
    ]));
    let unit = "aé日😀"; // 1 + 2 + 3 + 4 bytes
    let huge = unit.repeat(HUGE_CELL_BYTES / unit.len());
    let mut w =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema.clone(), None).unwrap();
    for g in 0..10i64 {
        let ids: Vec<i64> = (g * 100..g * 100 + 100).collect();
        let big: Vec<String> = ids
            .iter()
            .map(|&i| {
                if i == 500 {
                    huge.clone()
                } else {
                    format!("row-{i}")
                }
            })
            .collect();
        let b = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(ids)),
                Arc::new(StringArray::from(big)),
            ],
        )
        .unwrap();
        w.write(&b).unwrap();
        w.flush().unwrap();
    }
    w.close().unwrap();
}

fn scratch(name: &str) -> Generated {
    Generated(work_dir().join(format!("bdfv-{}-{name}", std::process::id())))
}

/// Rows and the longest string cell (in chars) of an Arrow page.
fn page_stats(bytes: Vec<u8>) -> (usize, usize) {
    use arrow::array::{Array, AsArray};
    let mut rows = 0;
    let mut longest = 0;
    for b in StreamReader::try_new(std::io::Cursor::new(bytes), None).unwrap() {
        let b = b.unwrap();
        rows += b.num_rows();
        for c in b.columns() {
            if let Some(s) = c.as_string_opt::<i32>() {
                longest = longest.max(
                    (0..s.len())
                        .filter(|&i| !s.is_null(i))
                        .map(|i| s.value(i).chars().count())
                        .max()
                        .unwrap_or(0),
                );
            }
        }
    }
    (rows, longest)
}

fn page_bytes(p: &mut Proc, offset: u64, limit: u64) -> (Vec<u8>, Duration) {
    let (v, a, d) = p.call(json!({"cmd": "page", "offset": offset, "limit": limit}));
    assert_eq!(v["ok"], true, "page failed: {v}");
    (a.unwrap(), d)
}

#[test]
#[ignore = "500 columns by 100,000 rows; run with --ignored"]
fn wide_rows_500_columns() {
    let _g = serial();
    let f = scratch("wide.parquet");
    let t = Instant::now();
    write_wide(&f.0, WIDE_ROWS);
    eprintln!(
        "WIDE generated {WIDE_ROWS} rows x {WIDE_COLUMNS} cols in {:.1?}, {} MB on disk",
        t.elapsed(),
        std::fs::metadata(&f.0).unwrap().len() / MB
    );

    let mut p = Proc::spawn(None);
    let (info, open_time) = open(&mut p, &f.0);
    eprintln!("WIDE open: {open_time:.2?}; RSS {} MB", p.rss_mb_now());
    assert_eq!(info["columns"].as_array().unwrap().len(), WIDE_COLUMNS);
    assert_eq!(info["loaded"], WIDE_ROWS);
    assert_eq!(info["capped"], false);
    assert!(
        open_time < Duration::from_secs(10),
        "open took {open_time:?}"
    );

    // A full 500-row page is 250,000 cells.
    let (a, d) = page_bytes(&mut p, 0, 500);
    eprintln!("WIDE page(0, 500): {d:.2?}, {} KB of Arrow", a.len() / 1024);
    assert_eq!(page_stats(a).0, 500);
    assert!(d < Duration::from_secs(2), "page took {d:?}");

    // Scroll to the last rows, and past them.
    let (a, d) = page_bytes(&mut p, WIDE_ROWS as u64 - 100, 500);
    eprintln!("WIDE page(last 100): {d:.2?}");
    assert_eq!(page_stats(a).0, 100);
    assert_eq!(page_stats(page_bytes(&mut p, WIDE_ROWS as u64, 500).0).0, 0);

    // Sort by one column of each type, then restore file order.
    for col in ["c000", "c001", "c002", "c003"] {
        let (v, _, d) = p.call(json!({"cmd": "sort", "column": col, "dir": "desc"}));
        assert_eq!(v["ok"], true, "{v}");
        let (a, pd) = page_bytes(&mut p, 0, 500);
        eprintln!("WIDE sort desc {col}: {d:.2?}, first page {pd:.2?}");
        assert_eq!(page_stats(a).0, 500);
        assert!(d < Duration::from_secs(10), "sort {col} took {d:?}");
    }
    let (v, _, _) = p.call(json!({"cmd": "sort"}));
    assert_eq!(v["ok"], true);
    eprintln!("WIDE peak RSS {} MB", p.finish_peak_mb());
}

#[test]
#[ignore = "500 columns by 100,000 rows; run with --ignored"]
fn wide_rows_capped_load_all_and_cancel() {
    let _g = serial();
    let f = scratch("wide-cap.parquet");
    write_wide(&f.0, WIDE_ROWS);

    // Capped open, sort at the cap, then load_all to the end.
    let mut p = Proc::spawn(Some(20_000));
    let (info, _) = open(&mut p, &f.0);
    assert_eq!(
        (info["loaded"].clone(), info["capped"].clone()),
        (json!(20_000), json!(true))
    );
    assert_eq!(info["rows"], WIDE_ROWS);
    let (v, _, d) = p.call(json!({"cmd": "sort", "column": "c001", "dir": "asc"}));
    assert_eq!(v["ok"], true);
    eprintln!("WIDE sort at cap (20k rows): {d:.2?}");
    let (v, _, d) = p.call(json!({"cmd": "load_all"}));
    eprintln!(
        "WIDE load_all 20k -> {}: {d:.2?}, reply {v}; peak RSS {} MB",
        WIDE_ROWS,
        p.rss_mb_now()
    );
    assert_eq!(
        (v["loaded"].clone(), v["capped"].clone()),
        (json!(WIDE_ROWS), json!(false))
    );
    assert!(d < Duration::from_secs(30), "load_all took {d:?}");
    assert_eq!(
        page_stats(page_bytes(&mut p, WIDE_ROWS as u64 - 10, 100).0).0,
        10
    );
    drop(p);

    // Cancel during open and during load_all.
    for during in ["open", "load_all"] {
        let mut p = Proc::spawn(Some(if during == "open" { 1_000_000 } else { 1_000 }));
        let id = if during == "open" {
            p.send(json!({"cmd": "open", "path": f.0.to_str().unwrap()}))
        } else {
            open(&mut p, &f.0);
            p.send(json!({"cmd": "load_all"}))
        };
        std::thread::sleep(Duration::from_millis(30));
        let t = Instant::now();
        p.send(json!({"cmd": "cancel", "target": id}));
        let (v, _) = p.recv(id);
        let latency = t.elapsed();
        eprintln!(
            "WIDE cancel during {during}: {latency:.2?}, reply ok={} kind={}",
            v["ok"], v["error"]["kind"]
        );
        assert!(v["ok"] == true || v["error"]["kind"] == "cancelled", "{v}");
        assert!(latency < Duration::from_secs(5));
        // The session is usable afterwards.
        if during == "load_all" {
            let (a, _) = page_bytes(&mut p, 0, 5);
            assert_eq!(page_stats(a).0, 5);
        }
    }
}

#[test]
#[ignore = "one 64 MB cell; run with --ignored"]
fn one_huge_cell() {
    let _g = serial();
    let f = scratch("huge.parquet");
    write_huge_cell(&f.0);
    eprintln!(
        "HUGE file {} MB on disk",
        std::fs::metadata(&f.0).unwrap().len() / MB
    );
    let mut p = Proc::spawn(None);
    let (info, open_time) = open(&mut p, &f.0);
    let after_open = p.rss_mb_now();
    eprintln!("HUGE open: {open_time:.2?}; RSS {after_open} MB");
    assert_eq!(info["loaded"], 1000);
    assert!(open_time < Duration::from_secs(10));

    // The page holding the cell: the cell is cut to 10,000 chars plus an ellipsis,
    // so the page stays small.
    let (a, d) = page_bytes(&mut p, 450, 100);
    let size = a.len();
    let (rows, longest) = page_stats(a);
    eprintln!(
        "HUGE page(450, 100): {d:.2?}, {} KB, longest cell {longest} chars",
        size / 1024
    );
    assert_eq!(rows, 100);
    assert_eq!(longest, 10_001);
    assert!(size < 2 * 1024 * 1024);
    assert!(d < Duration::from_secs(2));

    // Pages that do not hold it are unaffected, including the end of the file.
    let (a, _) = page_bytes(&mut p, 900, 500);
    assert_eq!(page_stats(a), (100, "row-999".len()));

    // Sorting by the column compares the full 64 MB value.
    for dir in ["asc", "desc"] {
        let (v, _, d) = p.call(json!({"cmd": "sort", "column": "big", "dir": dir}));
        assert_eq!(v["ok"], true, "{v}");
        eprintln!("HUGE sort {dir}: {d:.2?}");
        assert!(d < Duration::from_secs(5));
    }
    let (a, _) = page_bytes(&mut p, 0, 5);
    assert_eq!(page_stats(a).0, 5);
    let peak = p.finish_peak_mb();
    eprintln!("HUGE peak RSS {peak} MB");
    assert!(peak < 1024, "peak RSS {peak} MB");
}

/// 10.2M rows is over the 10M `load_all` budget: after load_all the file is
/// still capped, the sort covers the first 10M rows, the last loaded row is
/// reachable and the next one is not. Also: cancel during load_all.
#[test]
#[ignore = "generates a 10.2M-row file; needs about 1.6 GB of RAM"]
fn sort_at_cap_and_load_all_budget() {
    let _g = serial();
    let f = generate("--large", "over-budget.parquet", 10_200_000);
    let mut p = Proc::spawn(None);
    let (info, _) = open(&mut p, &f.0);
    assert_eq!(
        (
            info["rows"].clone(),
            info["loaded"].clone(),
            info["capped"].clone()
        ),
        (json!(10_200_000), json!(2_000_000), json!(true))
    );

    // Sort at the cap: still capped, the plugin shows "sorted over first 2000000 of 10200000 rows".
    let (v, _, d) = p.call(json!({"cmd": "sort", "column": "tag", "dir": "desc"}));
    assert_eq!(v["ok"], true);
    eprintln!("BUDGET sort at cap by tag desc: {d:.2?}");
    let (a, _) = page_bytes(&mut p, 1_999_950, 100);
    assert_eq!(page_stats(a).0, 50, "rows past the cap are not reachable");

    // Cancel during load_all leaves the 2M rows and the sort as they were.
    let id = p.send(json!({"cmd": "load_all"}));
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    p.send(json!({"cmd": "cancel", "target": id}));
    let (v, _) = p.recv(id);
    eprintln!(
        "BUDGET cancel during load_all: {:.2?}, kind {}",
        t.elapsed(),
        v["error"]["kind"]
    );
    assert_eq!(v["error"]["kind"], "cancelled", "{v}");
    assert!(t.elapsed() < Duration::from_secs(2));
    let (a, _) = page_bytes(&mut p, 1_999_950, 100);
    assert_eq!(page_stats(a).0, 50);

    // load_all to the budget.
    let (v, _, d) = p.call(json!({"cmd": "load_all"}));
    eprintln!(
        "BUDGET load_all: {d:.2?}, reply {v}; RSS {} MB",
        p.rss_mb_now()
    );
    assert_eq!(
        (v["loaded"].clone(), v["capped"].clone()),
        (json!(10_000_000), json!(true))
    );
    assert!(d < Duration::from_secs(60));
    // Scrolling to the end: the last loaded row is there, the next is not.
    let (a, d) = page_bytes(&mut p, 9_999_900, 500);
    eprintln!("BUDGET page at the end: {d:.2?}");
    assert_eq!(page_stats(a).0, 100);
    assert_eq!(page_stats(page_bytes(&mut p, 10_000_000, 500).0).0, 0);
    eprintln!("BUDGET peak RSS {} MB", p.finish_peak_mb());
}

/// 1M-row Avro: open under the documented budget, scroll to the end, sort.
#[test]
#[ignore = "generates a 1M-row Avro file; run with --ignored"]
fn avro_one_million_rows_open_scroll_and_sort() {
    let _g = serial();
    let f = generate("--large-avro", "one-million-budget.avro", 1_000_000);
    let mut p = Proc::spawn(None);
    let (info, d) = open(&mut p, &f.0);
    eprintln!("AVRO1M open: {d:.2?}; RSS {} MB", p.rss_mb_now());
    assert_eq!(
        (
            info["rows"].clone(),
            info["loaded"].clone(),
            info["capped"].clone()
        ),
        (json!(1_000_000), json!(1_000_000), json!(false))
    );
    assert!(d < Duration::from_secs(10), "open took {d:?}");
    let (rows, d) = page(&mut p, 999_900, 500);
    assert_eq!(rows, 100);
    assert!(d < Duration::from_secs(1));
    let (v, _, d) = p.call(json!({"cmd": "sort", "column": "tag", "dir": "desc"}));
    assert_eq!(v["ok"], true);
    eprintln!("AVRO1M sort by tag desc: {d:.2?}");
    let peak = p.finish_peak_mb();
    eprintln!("AVRO1M peak RSS {peak} MB");
    assert!(peak < 1536);
}

// Filter and export at scale. Same rules: `#[ignore]`, serialised, files deleted at the end. The numbers they print
// (lines starting "BUDGET") are recorded in docs/testing.md.

/// Reads frames until the final reply to `id`, skipping its `{"id", "progress"}` frames; returns the final reply and
/// the number of progress frames seen.
fn recv_final(p: &mut Proc, id: u64) -> (Value, usize) {
    let mut progress = 0;
    loop {
        let (kind, payload) = read_frame(&mut p.out).expect("frame");
        assert_eq!(kind, b'J');
        let v: Value = serde_json::from_slice(&payload).unwrap();
        if v["id"].as_u64() != Some(id) {
            continue;
        }
        if v.get("progress").is_some() {
            progress += 1;
            continue;
        }
        return (v, progress);
    }
}

/// Files in `dir` whose name starts with `prefix`.
fn leftovers(dir: &Path, prefix: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect()
}

/// A directory of its own for exports, removed on drop.
struct ExportDir(PathBuf, bool);
impl ExportDir {
    fn new(name: &str) -> ExportDir {
        let d = work_dir().join(format!("bdfv-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        ExportDir(d, false)
    }

    /// `$BDFV_SQL_KEEP_DIR` when set (the outputs stay there, for CI to pipe into `sqlite3`), else a scratch directory.
    fn keeping_or_new(name: &str) -> ExportDir {
        match std::env::var_os("BDFV_SQL_KEEP_DIR") {
            Some(d) => {
                std::fs::create_dir_all(&d).unwrap();
                ExportDir(PathBuf::from(d), true)
            }
            None => ExportDir::new(name),
        }
    }
}
impl Drop for ExportDir {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
#[ignore = "generates a 2M-row file; run with --ignored"]
fn filter_and_sort_two_million_rows_within_budget() {
    let _g = serial();
    let f = generate("--large", "filter-2m.parquet", 2_000_000);
    let mut p = Proc::spawn(None);
    let (info, _) = open(&mut p, &f.0);
    assert_eq!(info["loaded"], 2_000_000);

    // A text filter and a numeric range.
    let (v, _, d) = p.call(json!({"cmd": "filter", "filters": [
        {"column": "name", "op": "contains", "value": "row-9", "ignore_case": true}]}));
    assert_eq!(v["ok"], true, "{v}");
    let text_matched = v["matched"].as_u64().unwrap();
    eprintln!("BUDGET filter contains over 2M rows: {d:.2?}, matched {text_matched}");
    assert!(text_matched > 0 && text_matched < 2_000_000);
    assert!(d < Duration::from_secs(20), "filter took {d:?}");

    let (v, _, d) = p.call(json!({"cmd": "filter", "filters": [
        {"column": "id", "op": "between", "value": "100000", "value2": "1099999", "ignore_case": false}]}));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["matched"], 1_000_000);
    eprintln!("BUDGET filter between over 2M rows: {d:.2?}");
    assert!(d < Duration::from_secs(20), "filter took {d:?}");

    // Sort while the filter is active, then a page of the sorted, filtered view.
    let (v, _, d) = p.call(json!({"cmd": "sort", "column": "rnd", "dir": "desc"}));
    assert_eq!(v["ok"], true, "{v}");
    eprintln!("BUDGET sort 1M filtered rows by rnd: {d:.2?}");
    assert!(d < Duration::from_secs(20), "sort took {d:?}");
    let (rows, d) = page(&mut p, 999_900, 100);
    assert_eq!(rows, 100);
    eprintln!("BUDGET late page of the filtered, sorted view: {d:.2?}");
    assert!(d < Duration::from_secs(5), "page took {d:?}");
    // Filter with a sort active (the sort is kept).
    let (v, _, d) = p.call(json!({"cmd": "filter", "filters": [
        {"column": "name", "op": "contains", "value": "row-9", "ignore_case": true}]}));
    assert_eq!(v["matched"], text_matched);
    eprintln!("BUDGET filter with a sort active: {d:.2?}");
    assert!(d < Duration::from_secs(30), "filter took {d:?}");

    let peak = p.finish_peak_mb();
    eprintln!("BUDGET peak RSS filter+sort: {peak} MB");
    assert!(peak < 1536, "peak RSS {peak} MB is over 1.5 GB");
}

#[test]
#[ignore = "generates a 2M-row file and exports it twice; run with --ignored"]
fn export_two_million_rows_csv_and_json_streams_within_budget() {
    let _g = serial();
    let f = generate("--large", "export-2m.parquet", 2_000_000);
    let out = ExportDir::new("export-2m");
    let mut p = Proc::spawn(None);
    open(&mut p, &f.0);
    let before = p.rss_mb_now();

    for (format, name) in [("csv", "out.csv"), ("json", "out.json")] {
        let target = out.0.join(name);
        let t = Instant::now();
        let id = p.send(
            json!({"cmd": "export", "format": format, "path": target.to_str().unwrap(),
            "options": {}, "overwrite": false}),
        );
        let (v, progress) = recv_final(&mut p, id);
        let d = t.elapsed();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["rows_written"], 2_000_000);
        let size = std::fs::metadata(&target).unwrap().len();
        assert_eq!(v["bytes"], size);
        eprintln!(
            "BUDGET export {format} 2M rows: {d:.2?}, {} MB, {progress} progress frames, RSS now {} MB (before {before} MB)",
            size / MB,
            p.rss_mb_now()
        );
        assert!(progress > 0, "no progress frames");
        assert!(d < Duration::from_secs(120), "export took {d:?}");
    }
    let peak = p.finish_peak_mb();
    eprintln!("BUDGET peak RSS 2M exports: {peak} MB");
    assert!(peak < 1536, "peak RSS {peak} MB is over 1.5 GB");
    // Only the two outputs remain: no temp files.
    let mut names = leftovers(&out.0, "");
    names.sort();
    assert_eq!(names, vec!["out.csv", "out.json"]);
}

#[test]
#[ignore = "generates a 2M-row file; run with --ignored"]
fn export_cancel_is_prompt_and_leaves_no_files() {
    let _g = serial();
    let f = generate("--large", "export-cancel.parquet", 2_000_000);
    let out = ExportDir::new("export-cancel");
    let mut p = Proc::spawn(None);
    open(&mut p, &f.0);
    for format in ["csv", "json", "sql_multi"] {
        let target = out.0.join(format!("cancelled.{format}"));
        let id = p.send(
            json!({"cmd": "export", "format": format, "path": target.to_str().unwrap(),
            "options": {}, "overwrite": false}),
        );
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        p.send(json!({"cmd": "cancel", "target": id}));
        let (v, _) = recv_final(&mut p, id);
        let latency = t.elapsed();
        eprintln!(
            "BUDGET cancel during {format} export: {latency:.2?}, ok={} kind={}",
            v["ok"], v["error"]["kind"]
        );
        // A fast machine may finish before the cancel lands; then the file is whole and is removed here.
        if v["ok"] == true {
            let _ = std::fs::remove_file(&target);
        } else {
            assert_eq!(v["error"]["kind"], "cancelled", "{v}");
        }
        assert!(latency < Duration::from_secs(2), "cancel took {latency:?}");
        assert_eq!(leftovers(&out.0, ""), Vec::<String>::new(), "{format}");
    }
    // The process is still usable.
    let (rows, _) = page(&mut p, 0, 5);
    assert_eq!(rows, 5);
}

#[test]
#[ignore = "500 columns by 100,000 rows; run with --ignored"]
fn sql_export_of_the_wide_row_file() {
    let _g = serial();
    let f = scratch("wide-sql.parquet");
    write_wide(&f.0, WIDE_ROWS);
    let out = ExportDir::keeping_or_new("wide-sql");
    let mut p = Proc::spawn(None);
    open(&mut p, &f.0);
    for (format, name) in [
        ("sql_multi", "wide-multi.sql"),
        ("sql_single", "wide-single.sql"),
    ] {
        let target = out.0.join(name);
        let t = Instant::now();
        let id = p.send(
            json!({"cmd": "export", "format": format, "path": target.to_str().unwrap(),
            "options": {"table_name": "wide"}, "overwrite": false}),
        );
        let (v, _) = recv_final(&mut p, id);
        let d = t.elapsed();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["rows_written"], WIDE_ROWS);
        let size = std::fs::metadata(&target).unwrap().len();
        eprintln!(
            "BUDGET export {format} {WIDE_COLUMNS} columns x {WIDE_ROWS} rows: {d:.2?}, {} MB, RSS now {} MB",
            size / MB,
            p.rss_mb_now()
        );
        assert!(d < Duration::from_secs(120), "export took {d:?}");
    }
    let peak = p.finish_peak_mb();
    eprintln!("BUDGET peak RSS wide SQL exports: {peak} MB");
    assert!(peak < 1536, "peak RSS {peak} MB is over 1.5 GB");
}

/// Rows of the big-text file and bytes of text in each.
const BIG_TEXT_ROWS: i64 = 400;
const BIG_TEXT_BYTES: usize = 1024 * 1024;

/// `BIG_TEXT_ROWS` rows of `id` and a `BIG_TEXT_BYTES` text cell, ten rows per row group.
fn write_big_text(path: &Path) {
    use arrow::array::{Int64Array, RecordBatch, StringArray};
    use arrow::datatypes::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;

    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("t", DataType::Utf8, false),
    ]));
    let mut w =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema.clone(), None).unwrap();
    for g in 0..BIG_TEXT_ROWS / 10 {
        let ids: Vec<i64> = (g * 10..g * 10 + 10).collect();
        let text: Vec<String> = ids
            .iter()
            .map(|&i| {
                let mut s = format!("row-{i}-");
                s.push_str(&"x".repeat(BIG_TEXT_BYTES - s.len()));
                s
            })
            .collect();
        let b = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(ids)),
                Arc::new(StringArray::from(text)),
            ],
        )
        .unwrap();
        w.write(&b).unwrap();
        w.flush().unwrap();
    }
    w.close().unwrap();
}

/// The review scenario for the export window: 400 rows of 1 MB text (under the
/// open budget), filter `id >= 0` (so every window is a gathered copy), export
/// CSV, JSON and SQL and ask for the text. A first process only opens and filters,
/// for the baseline; the export may add only a few windows on top of it.
#[test]
#[ignore = "400 rows of 1 MB text; run with --ignored"]
fn filtered_export_of_big_text_rows_stays_near_the_loaded_size() {
    let _g = serial();
    let f = scratch("big-text.parquet");
    write_big_text(&f.0);
    let filter = json!({"cmd": "filter", "filters": [
        {"column": "id", "op": "ge", "value": "0", "ignore_case": false}]});

    let mut base = Proc::spawn(None);
    let (info, _) = open(&mut base, &f.0);
    assert_eq!(info["loaded"], BIG_TEXT_ROWS);
    let (v, _, _) = base.call(filter.clone());
    assert_eq!(v["matched"], BIG_TEXT_ROWS, "{v}");
    let baseline = base.finish_peak_mb();

    let out = ExportDir::new("big-text");
    let mut p = Proc::spawn(None);
    open(&mut p, &f.0);
    let (v, _, _) = p.call(filter);
    assert_eq!(v["matched"], BIG_TEXT_ROWS, "{v}");
    for (format, name) in [
        ("csv", "out.csv"),
        ("json", "out.json"),
        ("sql_multi", "out.sql"),
    ] {
        let target = out.0.join(name);
        let t = Instant::now();
        let id = p.send(
            json!({"cmd": "export", "format": format, "path": target.to_str().unwrap(),
            "options": {}, "overwrite": false}),
        );
        let (v, _) = recv_final(&mut p, id);
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["rows_written"], BIG_TEXT_ROWS);
        eprintln!(
            "BUDGET filtered export {format} of 400 x 1 MB rows: {:.2?}, {} MB, RSS now {} MB",
            t.elapsed(),
            std::fs::metadata(&target).unwrap().len() / MB,
            p.rss_mb_now()
        );
    }
    let (v, _, _) = p.call(json!({"cmd": "export_text", "format": "csv", "options": {}}));
    assert_eq!(v["ok"], true);
    assert_eq!(v["truncated"], true);
    let peak = p.finish_peak_mb();
    eprintln!(
        "BUDGET peak RSS 400 x 1 MB rows: open+filter {baseline} MB, with the exports {peak} MB"
    );
    assert!(
        peak < baseline + 256,
        "the exports added {} MB over open+filter ({baseline} MB)",
        peak.saturating_sub(baseline)
    );
}
