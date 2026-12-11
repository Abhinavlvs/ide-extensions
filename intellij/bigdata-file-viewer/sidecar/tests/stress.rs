//! Randomised command sequences against the real `bdfv-sidecar` binary.
//!
//! Each sequence is a random mix of open (good, bad, twice), page (also before
//! any open), sort, cancel, load_all, garbage lines and close, sent either one
//! at a time or all at once. Checked: every command gets exactly one reply,
//! replies to queued commands come back in send order, every frame parses,
//! an Arrow frame follows exactly the page replies and decodes, the outcome
//! matches a small model of "is a file open", nothing but frames is written
//! to stdout, and the process exits 0 after close or end of input.
//!
//! `BDFV_STRESS_SEQS` sets the number of sequences (default 1000).

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use arrow::ipc::reader::StreamReader;
use bdfv_sidecar::protocol::read_frame;
use bdfv_sidecar::testsupport::{fixture, Rng};
use serde_json::{json, Value};

const WAIT: Duration = Duration::from_secs(30);

enum Out {
    Frame(u8, Vec<u8>),
    /// stdout ended; `true` when it ended exactly at a frame boundary.
    End(bool),
}

struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Out>,
}

impl Proc {
    fn start() -> Proc {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            loop {
                // At a frame boundary the stream may end; inside a frame it may not.
                match out.fill_buf() {
                    Ok([]) => return drop(tx.send(Out::End(true))),
                    Ok(_) => {}
                    Err(_) => return drop(tx.send(Out::End(false))),
                }
                match read_frame(&mut out) {
                    Ok((k, p)) => {
                        if tx.send(Out::Frame(k, p)).is_err() {
                            return;
                        }
                    }
                    Err(_) => return drop(tx.send(Out::End(false))),
                }
            }
        });
        Proc { child, stdin, rx }
    }

    fn send_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn frame(&mut self, what: &str) -> (u8, Vec<u8>) {
        match self.rx.recv_timeout(WAIT) {
            Ok(Out::Frame(k, p)) => (k, p),
            Ok(Out::End(clean)) => panic!("{what}: stdout ended early (clean: {clean})"),
            Err(RecvTimeoutError::Timeout) => panic!("{what}: no frame within {WAIT:?}: hang"),
            Err(RecvTimeoutError::Disconnected) => panic!("{what}: reader thread gone"),
        }
    }

    /// One reply: the J frame, plus the A frame that must follow a page reply.
    fn reply(&mut self, what: &str) -> (Value, Option<Vec<u8>>) {
        let (k, p) = self.frame(what);
        assert_eq!(k, b'J', "{what}: expected a J frame, got {k}");
        let v: Value =
            serde_json::from_slice(&p).unwrap_or_else(|e| panic!("{what}: bad JSON: {e}"));
        let arrow = (v["ok"] == true && v.get("offset").is_some()).then(|| {
            let (k, a) = self.frame(what);
            assert_eq!(k, b'A', "{what}: page reply not followed by an Arrow frame");
            a
        });
        (v, arrow)
    }

    /// After the last reply: stdin closed (unless close was sent), the process
    /// exits 0 and stdout ends on a frame boundary with nothing more on it.
    fn finish(mut self, what: &str) {
        self.stdin = None;
        let t = Instant::now();
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            assert!(t.elapsed() < WAIT, "{what}: process did not exit");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(status.success(), "{what}: exit status {status}");
        match self.rx.recv_timeout(WAIT) {
            Ok(Out::End(true)) => {}
            Ok(Out::End(false)) => panic!("{what}: stdout ended inside a frame"),
            Ok(Out::Frame(k, p)) => panic!(
                "{what}: stray output after the last reply: kind {k}, {}",
                String::from_utf8_lossy(&p)
            ),
            Err(e) => panic!("{what}: {e:?}"),
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Debug)]
enum Cmd {
    Open(&'static str),
    Page(u64, u64),
    Sort(Option<&'static str>, &'static str),
    Cancel(u64),
    LoadAll,
    Garbage(&'static str),
    Close,
}

const OPENABLE: &[&str] = &[
    "flat.parquet",
    "flat.avro",
    "nested.parquet",
    "nullable.avro",
    "zstd.parquet",
    "types.parquet",
    "types.avro",
];
const BAD: &[&str] = &[
    "corrupt.parquet",
    "empty.parquet",
    "empty.avro",
    "unsupported_codec.parquet",
    "missing-file.parquet",
    "no-extension",
];
const COLUMNS: &[&str] = &["id", "name", "score", "big", "s", "address", "nope"];
const GARBAGE: &[&str] = &[
    "not json at all",
    "{\"cmd\":\"page\"}",
    "{\"id\":\"x\",\"cmd\":\"page\"}",
    "[1,2,3]",
    "{\"id\":1",
];
/// Garbage that has a numeric id: answered as a queued command.
const UNKNOWN: &str = "frobnicate";

fn gen(rng: &mut Rng, lockstep: bool) -> Vec<Cmd> {
    let n = 1 + rng.below(12);
    let mut seq = Vec::new();
    for i in 0..n {
        let c = match rng.below(14) {
            0..=2 => Cmd::Open(rng.pick(OPENABLE)),
            3 => Cmd::Open(rng.pick(BAD)),
            4..=6 => Cmd::Page(rng.below(8) as u64 * 3, 1 + rng.below(20) as u64),
            7..=8 => Cmd::Sort(Some(rng.pick(COLUMNS)), rng.pick(&["asc", "desc"])),
            9 => Cmd::Sort(None, "asc"),
            10 if !lockstep || i > 0 => Cmd::Cancel(1 + rng.below(i.max(1)) as u64),
            11 => Cmd::LoadAll,
            12 => Cmd::Garbage(rng.pick(GARBAGE)),
            13 if i + 1 >= n.min(3) => {
                seq.push(Cmd::Close);
                break;
            }
            _ => Cmd::Page(0, 5),
        };
        seq.push(c);
    }
    seq
}

fn line(id: u64, c: &Cmd) -> String {
    let path = |n: &str| fixture(n).to_str().unwrap().to_string();
    match c {
        Cmd::Open(n) => json!({"id": id, "cmd": "open", "path": path(n)}).to_string(),
        Cmd::Page(o, l) => json!({"id": id, "cmd": "page", "offset": o, "limit": l}).to_string(),
        Cmd::Sort(Some(col), d) => {
            json!({"id": id, "cmd": "sort", "column": col, "dir": d}).to_string()
        }
        Cmd::Sort(None, _) => json!({"id": id, "cmd": "sort"}).to_string(),
        Cmd::Cancel(t) => json!({"id": id, "cmd": "cancel", "target": t}).to_string(),
        Cmd::LoadAll => json!({"id": id, "cmd": "load_all"}).to_string(),
        Cmd::Garbage(g) => g.to_string(),
        Cmd::Close => json!({"id": id, "cmd": "close"}).to_string(),
    }
}

/// What the checker knows about the session while walking the replies.
#[derive(Default)]
struct Model {
    opened: Option<Vec<String>>,
}

fn kind(v: &Value) -> &str {
    v["error"]["kind"].as_str().unwrap_or("")
}

fn check(
    c: &Cmd,
    id: u64,
    v: &Value,
    arrow: Option<&Vec<u8>>,
    m: &mut Model,
    maybe_cancelled: bool,
    what: &str,
) {
    let ctx = format!("{what}: {c:?} id {id} -> {v}");
    assert_eq!(v["id"], id, "{ctx}");
    let cancelled = v["ok"] == false && kind(v) == "cancelled";
    match c {
        Cmd::Open(n) => {
            if cancelled {
                assert!(maybe_cancelled, "{ctx}");
                m.opened = None;
            } else if OPENABLE.contains(n) {
                assert_eq!(v["ok"], true, "{ctx}");
                assert!(v["loaded"].as_u64().unwrap() > 0, "{ctx}");
                m.opened = Some(
                    v["columns"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| c["name"].as_str().unwrap().to_string())
                        .collect(),
                );
            } else {
                let want = match *n {
                    "corrupt.parquet" => "corrupt",
                    "empty.parquet" | "empty.avro" => "empty",
                    "unsupported_codec.parquet" => "unsupported_codec",
                    _ => "io",
                };
                assert_eq!(v["ok"], false, "{ctx}");
                assert_eq!(kind(v), want, "{ctx}");
                m.opened = None; // a failed open closes the previous file
            }
        }
        Cmd::Page(o, _) => {
            if m.opened.is_some() {
                assert_eq!(v["ok"], true, "{ctx}");
                assert_eq!(v["offset"], *o, "{ctx}");
                let a = arrow.expect("arrow frame");
                let rows: usize = StreamReader::try_new(std::io::Cursor::new(a.clone()), None)
                    .unwrap()
                    .map(|b| b.unwrap().num_rows())
                    .sum();
                assert_eq!(v["rows"], rows, "{ctx}");
            } else {
                assert_eq!((v["ok"].clone(), kind(v)), (json!(false), "io"), "{ctx}");
            }
        }
        Cmd::Sort(col, _) => match &m.opened {
            None => assert_eq!((v["ok"].clone(), kind(v)), (json!(false), "io"), "{ctx}"),
            Some(cols) => {
                let known = col.is_none_or(|c| cols.iter().any(|n| n == c));
                if known {
                    assert_eq!(v["ok"], true, "{ctx}");
                } else {
                    assert_eq!((v["ok"].clone(), kind(v)), (json!(false), "io"), "{ctx}");
                }
            }
        },
        Cmd::LoadAll => {
            if m.opened.is_none() {
                assert_eq!((v["ok"].clone(), kind(v)), (json!(false), "io"), "{ctx}");
            } else if cancelled {
                assert!(maybe_cancelled, "{ctx}");
            } else {
                assert_eq!(v["ok"], true, "{ctx}");
                assert_eq!(v["capped"], false, "{ctx}");
            }
        }
        Cmd::Garbage(g) if *g == UNKNOWN => assert_eq!(kind(v), "io", "{ctx}"),
        Cmd::Cancel(_) | Cmd::Garbage(_) | Cmd::Close => unreachable!(),
    }
}

fn run_sequence(seed: u64) {
    let mut rng = Rng((0x2545_F491_4F6C_DD1D ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1);
    let lockstep = rng.below(2) == 0;
    let mut seq = gen(&mut rng, lockstep);
    if rng.below(8) == 0 {
        // Never after a close: nothing answers it.
        let room = seq.len() - usize::from(matches!(seq.last(), Some(Cmd::Close)));
        seq.insert(rng.below(room + 1), Cmd::Garbage(UNKNOWN));
    }
    let what = format!(
        "seed {seed} ({}) {seq:?}",
        if lockstep { "lockstep" } else { "pipelined" }
    );
    let mut p = Proc::start();

    // Ids: one per command, in order. Garbage lines carry no id (except UNKNOWN).
    let mut queued: Vec<(u64, Cmd)> = Vec::new();
    let mut targeted: Vec<u64> = Vec::new();
    let mut loose_replies = 0; // cancel replies and id-0 errors expected
    let mut sent_close = false;
    let mut model = Model::default();
    let mut checked = 0;

    for (i, c) in seq.iter().enumerate() {
        let id = i as u64 + 1;
        let text = match c {
            Cmd::Garbage(g) if *g == UNKNOWN => json!({"id": id, "cmd": UNKNOWN}).to_string(),
            _ => line(id, c),
        };
        p.send_line(&text);
        match c {
            Cmd::Cancel(t) => {
                targeted.push(*t);
                loose_replies += 1;
            }
            Cmd::Garbage(g) if *g != UNKNOWN => loose_replies += 1,
            Cmd::Close => {
                sent_close = true;
                queued.push((id, c.clone()));
            }
            _ => queued.push((id, c.clone())),
        }
        if lockstep {
            // Wait for the reply to whatever was just sent.
            let (v, a) = p.reply(&what);
            match c {
                Cmd::Cancel(_) | Cmd::Garbage(_) if !matches!(c, Cmd::Garbage(g) if *g == UNKNOWN) =>
                {
                    loose_replies -= 1;
                    if matches!(c, Cmd::Cancel(_)) {
                        assert_eq!(v["ok"], true, "{what}: {v}");
                        assert_eq!(v["id"], id, "{what}: {v}");
                    } else {
                        assert_eq!(
                            (v["id"].clone(), v["ok"].clone()),
                            (json!(0), json!(false)),
                            "{what}: {v}"
                        );
                    }
                }
                Cmd::Close => assert_eq!(v["ok"], true, "{what}: {v}"),
                _ => {
                    check(c, id, &v, a.as_ref(), &mut model, false, &what);
                    checked += 1;
                }
            }
        }
    }
    if !lockstep {
        let mut next_queued = 0;
        let expect = queued.len() + loose_replies;
        for _ in 0..expect {
            let (v, a) = p.reply(&what);
            let rid = v["id"].as_u64().unwrap();
            if rid == 0 {
                assert_eq!(v["ok"], false, "{what}: {v}");
                loose_replies -= 1;
                continue;
            }
            if let Some(Cmd::Cancel(_)) = seq.get(rid as usize - 1) {
                assert_eq!(v["ok"], true, "{what}: {v}");
                loose_replies -= 1;
                continue;
            }
            // A queued reply: they must come in send order.
            let (qid, c) = &queued[next_queued];
            assert_eq!(rid, *qid, "{what}: replies out of order: {v}");
            next_queued += 1;
            if matches!(c, Cmd::Close) {
                assert_eq!(v["ok"], true, "{what}: {v}");
            } else {
                check(
                    c,
                    *qid,
                    &v,
                    a.as_ref(),
                    &mut model,
                    targeted.contains(qid),
                    &what,
                );
                checked += 1;
            }
        }
        assert_eq!(next_queued, queued.len(), "{what}");
        assert_eq!(loose_replies, 0, "{what}");
    }
    let _ = (sent_close, checked);
    p.finish(&what);
}

fn sequences() -> u64 {
    std::env::var("BDFV_STRESS_SEQS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000)
}

#[test]
fn randomised_command_sequences_keep_the_protocol_honest() {
    let total = sequences();
    let threads = 4;
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            std::thread::spawn(move || {
                let mut s = t;
                while s < total {
                    run_sequence(s);
                    s += threads;
                }
            })
        })
        .collect();
    for h in handles {
        if let Err(e) = h.join() {
            std::panic::resume_unwind(e);
        }
    }
}

#[test]
fn page_before_open_and_double_open_and_double_close() {
    let mut p = Proc::start();
    let path = fixture("flat.parquet");
    let open =
        |id: u64| json!({"id": id, "cmd": "open", "path": path.to_str().unwrap()}).to_string();
    p.send_line(&json!({"id": 1, "cmd": "page", "offset": 0, "limit": 5}).to_string());
    let (v, a) = p.reply("page before open");
    assert_eq!((v["ok"].clone(), kind(&v)), (json!(false), "io"));
    assert!(a.is_none());
    p.send_line(&open(2));
    assert_eq!(p.reply("open").0["ok"], true);
    p.send_line(&open(3));
    let (v, _) = p.reply("second open");
    assert_eq!(v["ok"], true);
    assert_eq!(v["loaded"], 5);
    p.send_line(&json!({"id": 4, "cmd": "close"}).to_string());
    assert_eq!(p.reply("close").0["ok"], true);
    // The process exits after close; a second close has nobody to answer it.
    p.finish("double close");
}

#[test]
fn an_unparseable_row_cap_falls_back_to_the_default() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"))
        .env("BDFV_CAP_ROWS", "lots")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let path = fixture("flat.parquet");
    writeln!(
        stdin,
        "{}",
        json!({"id": 1, "cmd": "open", "path": path.to_str().unwrap()})
    )
    .unwrap();
    drop(stdin);
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let (_, p) = read_frame(&mut out).unwrap();
    let v: Value = serde_json::from_slice(&p).unwrap();
    assert_eq!(
        (v["ok"].clone(), v["loaded"].clone(), v["capped"].clone()),
        (json!(true), json!(5), json!(false))
    );
    assert!(child.wait().unwrap().success());
}
