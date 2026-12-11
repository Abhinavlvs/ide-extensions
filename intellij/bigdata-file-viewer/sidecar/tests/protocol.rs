use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use arrow::array::{Array, Int64Array};
use arrow::ipc::reader::StreamReader;
use bdfv_sidecar::protocol::{read_frame, write_frame};
use serde_json::{json, Value};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(name)
}

struct Sidecar {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Sidecar {
    fn start(envs: &[(&str, &str)]) -> Sidecar {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Sidecar {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn frame(&mut self) -> (u8, Vec<u8>) {
        read_frame(&mut self.stdout).unwrap()
    }

    fn json(&mut self) -> Value {
        let (k, p) = self.frame();
        assert_eq!(k, b'J');
        serde_json::from_slice(&p).unwrap()
    }

    /// Next J frame for `id`, skipping progress frames.
    fn reply(&mut self, id: u64) -> Value {
        loop {
            let v = self.json();
            if v.get("progress").is_some() {
                continue;
            }
            assert_eq!(v["id"], id, "{v}");
            return v;
        }
    }

    fn open(&mut self, id: u64, path: &Path) -> Value {
        self.send(json!({"id": id, "cmd": "open", "path": path.to_str().unwrap()}));
        self.reply(id)
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ids_of(ipc: &[u8]) -> Vec<i64> {
    let reader = StreamReader::try_new(std::io::Cursor::new(ipc.to_vec()), None).unwrap();
    let mut out = Vec::new();
    for b in reader {
        let b = b.unwrap();
        let col = arrow::compute::cast(b.column(0), &arrow::datatypes::DataType::Int64).unwrap();
        let a = col.as_any().downcast_ref::<Int64Array>().unwrap();
        out.extend((0..a.len()).map(|i| a.value(i)));
    }
    out
}

#[test]
fn frame_round_trip() {
    let mut buf = Vec::new();
    write_frame(&mut buf, b'J', b"{}").unwrap();
    assert_eq!(&buf[..5], &[0, 0, 0, 2, b'J']);
    let (k, p) = read_frame(&mut std::io::Cursor::new(buf)).unwrap();
    assert_eq!((k, p), (b'J', b"{}".to_vec()));
}

#[test]
fn open_flat_parquet_reply() {
    let mut s = Sidecar::start(&[]);
    let r = s.open(1, &fixture("flat.parquet"));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["format"], "parquet");
    assert!(r["columns"][0]["name"].is_string());
    assert!(r["columns"][0]["type"].is_string());
    assert!(r["rows"].as_u64().unwrap() > 0);
    assert_eq!(r["loaded"], r["rows"]);
    assert_eq!(r["matched"], r["loaded"]);
    assert_eq!(r["capped"], false);
}

#[test]
fn page_returns_status_then_arrow_frame() {
    let mut s = Sidecar::start(&[]);
    let open = s.open(1, &fixture("flat.parquet"));
    let total = open["rows"].as_u64().unwrap();
    s.send(json!({"id": 2, "cmd": "page", "offset": 0, "limit": 3}));
    let st = s.reply(2);
    assert_eq!(st["ok"], true);
    assert_eq!(st["offset"], 0);
    let want = 3.min(total);
    assert_eq!(st["rows"], want);
    let (k, p) = s.frame();
    assert_eq!(k, b'A');
    let reader = StreamReader::try_new(std::io::Cursor::new(p), None).unwrap();
    let n: usize = reader.map(|b| b.unwrap().num_rows()).sum();
    assert_eq!(n as u64, want);
}

#[test]
fn sort_then_page_is_ordered() {
    let mut s = Sidecar::start(&[]);
    let open = s.open(1, &fixture("flat.parquet"));
    let col = open["columns"][0]["name"].as_str().unwrap().to_string();
    s.send(json!({"id": 2, "cmd": "sort", "column": col, "dir": "desc"}));
    assert_eq!(s.reply(2)["ok"], true);
    s.send(json!({"id": 3, "cmd": "page", "offset": 0, "limit": 100}));
    assert_eq!(s.reply(3)["ok"], true);
    let (k, p) = s.frame();
    assert_eq!(k, b'A');
    let ids = ids_of(&p);
    assert!(ids.len() > 1);
    assert!(ids.windows(2).all(|w| w[0] >= w[1]), "{ids:?}");
    // Clearing the sort restores file order.
    s.send(json!({"id": 4, "cmd": "sort", "column": null, "dir": "asc"}));
    assert_eq!(s.reply(4)["ok"], true);
}

#[test]
fn open_corrupt_returns_error_frame_kind_corrupt() {
    let mut s = Sidecar::start(&[]);
    let r = s.open(7, &fixture("corrupt.parquet"));
    assert_eq!(r["ok"], false);
    assert_eq!(r["error"]["kind"], "corrupt");
    assert!(r["error"]["message"].is_string());
    // Still alive; malformed input gets an id 0 error and does not kill it.
    writeln!(s.stdin, "not json").unwrap();
    s.stdin.flush().unwrap();
    let e = s.reply(0);
    assert_eq!(e["ok"], false);
    let r = s.open(8, &fixture("flat.parquet"));
    assert_eq!(r["ok"], true);
}

#[test]
fn cancel_stops_long_load() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big.parquet");
    let status = Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .args(["--large", big.to_str().unwrap(), "--rows", "2000000"])
        .status()
        .unwrap();
    assert!(status.success());

    let mut s = Sidecar::start(&[]);
    let t = Instant::now();
    s.send(json!({"id": 1, "cmd": "open", "path": big.to_str().unwrap()}));
    s.send(json!({"id": 2, "cmd": "cancel", "target": 1}));
    // Replies for 1 and 2 may arrive in either order.
    let mut open = None;
    let mut cancel = None;
    while open.is_none() || cancel.is_none() {
        let v = s.json();
        if v.get("progress").is_some() {
            continue;
        }
        match v["id"].as_u64().unwrap() {
            1 => open = Some(v),
            2 => cancel = Some(v),
            other => panic!("unexpected id {other}"),
        }
    }
    assert_eq!(cancel.unwrap()["ok"], true);
    let open = open.unwrap();
    if open["ok"] == false {
        assert_eq!(open["error"]["kind"], "cancelled", "{open}");
    }
    assert!(
        t.elapsed() < Duration::from_secs(60),
        "cancel took too long"
    );
    // The process still answers the next command.
    let r = s.open(3, &fixture("flat.parquet"));
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn cancel_load_all_reports_cancelled_or_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big.parquet");
    assert!(Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .args(["--large", big.to_str().unwrap(), "--rows", "300000"])
        .status()
        .unwrap()
        .success());
    let mut s = Sidecar::start(&[("BDFV_CAP_ROWS", "1000")]);
    let r = s.open(1, &big);
    assert_eq!(r["capped"], true, "{r}");
    assert_eq!(r["loaded"], 1000);
    s.send(json!({"id": 2, "cmd": "load_all"}));
    s.send(json!({"id": 3, "cmd": "cancel", "target": 2}));
    let mut seen = 0;
    while seen < 2 {
        let v = s.json();
        if v.get("progress").is_some() {
            continue;
        }
        if v["id"] == 2 && v["ok"] == false {
            assert_eq!(v["error"]["kind"], "cancelled");
        }
        seen += 1;
    }
    s.send(json!({"id": 4, "cmd": "page", "offset": 0, "limit": 2}));
    assert_eq!(s.reply(4)["ok"], true);
    let _ = s.frame();
}

#[test]
fn path_with_spaces_and_non_ascii_opens() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("dir with spaces");
    std::fs::create_dir(&sub).unwrap();
    let dest = sub.join("donn\u{e9}es.parquet");
    std::fs::copy(fixture("flat.parquet"), &dest).unwrap();
    let mut s = Sidecar::start(&[]);
    let r = s.open(1, &dest);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["format"], "parquet");
}

#[test]
fn close_replies_then_exits_and_eof_exits() {
    let mut s = Sidecar::start(&[]);
    s.send(json!({"id": 1, "cmd": "close"}));
    assert_eq!(s.reply(1)["ok"], true);
    assert!(s.child.wait().unwrap().success());

    let mut s = Sidecar::start(&[]);
    drop(std::mem::replace(
        &mut s.stdin,
        Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
            .stdin
            .take()
            .unwrap(),
    ));
    assert!(s.child.wait().unwrap().success());
}

#[test]
fn stdout_lines_are_never_raw_text() {
    // Every byte on stdout must parse as frames: open then close, then EOF.
    let mut s = Sidecar::start(&[]);
    let _ = s.open(1, &fixture("flat.parquet"));
    s.send(json!({"id": 2, "cmd": "close"}));
    let _ = s.reply(2);
    let mut rest = String::new();
    let _ = s.stdout.read_line(&mut rest);
    assert!(rest.is_empty());
}

#[test]
fn back_to_back_commands_run_in_order() {
    let mut s = Sidecar::start(&[]);
    let path = fixture("flat.parquet");
    let open = json!({"id": 1, "cmd": "open", "path": path.to_str().unwrap()});
    let col = "id";
    let batch = format!(
        "{open}\n{}\n{}\n",
        json!({"id": 2, "cmd": "sort", "column": col, "dir": "desc"}),
        json!({"id": 3, "cmd": "page", "offset": 0, "limit": 100})
    );
    s.stdin.write_all(batch.as_bytes()).unwrap();
    s.stdin.flush().unwrap();
    let r = s.reply(1);
    assert_eq!(r["ok"], true, "{r}");
    let col0 = r["columns"][0]["name"].as_str().unwrap().to_string();
    let r = s.reply(2);
    if col0 == col {
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(s.reply(3)["ok"], true);
        let (k, p) = s.frame();
        assert_eq!(k, b'A');
        let ids = ids_of(&p);
        assert!(ids.windows(2).all(|w| w[0] >= w[1]), "{ids:?}");
    } else {
        // Column naming differs: the sort must at least not fail with "no file is open".
        assert!(!r.to_string().contains("no file is open"), "{r}");
    }
}

#[test]
fn invalid_utf8_line_is_rejected_and_loop_continues() {
    let mut s = Sidecar::start(&[]);
    s.stdin
        .write_all(b"{\"id\":5,\"cmd\":\"\xff\xfe\"}\n")
        .unwrap();
    let e = s.reply(0);
    assert_eq!(e["ok"], false);
    assert_eq!(e["error"]["kind"], "io");
    assert_eq!(e["error"]["message"], "invalid UTF-8 in command");
    assert_eq!(s.open(6, &fixture("flat.parquet"))["ok"], true);
}

#[test]
fn overlong_line_is_rejected_and_loop_continues() {
    let mut s = Sidecar::start(&[]);
    let mut line = vec![b'x'; 3 * 1024 * 1024];
    line.push(b'\n');
    s.stdin.write_all(&line).unwrap();
    let e = s.reply(0);
    assert_eq!(e["ok"], false);
    assert_eq!(e["error"]["kind"], "io");
    assert_eq!(s.open(6, &fixture("flat.parquet"))["ok"], true);
}

#[test]
fn eof_drains_queued_replies_and_exits_zero() {
    let mut s = Sidecar::start(&[]);
    let path = fixture("flat.parquet");
    let batch = format!(
        "{}\n{}\n",
        json!({"id": 1, "cmd": "open", "path": path.to_str().unwrap()}),
        json!({"id": 2, "cmd": "page", "offset": 0, "limit": 5})
    );
    s.stdin.write_all(batch.as_bytes()).unwrap();
    s.stdin.flush().unwrap();
    let stdin = std::mem::replace(&mut s.stdin, spare_stdin());
    drop(stdin);
    assert_eq!(s.reply(1)["ok"], true);
    assert_eq!(s.reply(2)["ok"], true);
    let (k, p) = s.frame();
    assert_eq!(k, b'A');
    assert!(!p.is_empty());
    assert!(s.child.wait().unwrap().success());
}

fn spare_stdin() -> ChildStdin {
    // `true` exits at once; only its (unused) stdin pipe handle is kept.
    let mut c = Command::new("true").stdin(Stdio::piped()).spawn().unwrap();
    let h = c.stdin.take().unwrap();
    c.wait().unwrap();
    h
}

#[test]
fn filter_then_page_over_stdio_returns_the_matching_rows() {
    let mut s = Sidecar::start(&[]);
    s.open(1, &fixture("flat.parquet"));
    s.send(json!({"id": 2, "cmd": "filter", "filters": [
        {"column": "id", "op": "between", "value": "2", "value2": "4", "ignore_case": false}]}));
    let r = s.reply(2);
    assert_eq!(
        (r["ok"].clone(), r["matched"].clone(), r["loaded"].clone()),
        (json!(true), json!(3), json!(5))
    );
    s.send(json!({"id": 3, "cmd": "page", "offset": 0, "limit": 100}));
    assert_eq!(s.reply(3)["rows"], 3);
    let (k, p) = s.frame();
    assert_eq!(k, b'A');
    assert_eq!(ids_of(&p), vec![2, 3, 4]);
    s.send(json!({"id": 4, "cmd": "filter", "filters": []}));
    assert_eq!(s.reply(4)["matched"], 5);
}

#[test]
fn cancel_during_filter_reports_cancelled_and_keeps_the_previous_view() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big.parquet");
    assert!(Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .args(["--large", big.to_str().unwrap(), "--rows", "1000000"])
        .status()
        .unwrap()
        .success());
    let mut s = Sidecar::start(&[]);
    let open = s.open(1, &big);
    assert_eq!(open["matched"], open["loaded"]);
    s.send(json!({"id": 2, "cmd": "filter", "filters": [
        {"column": "name", "op": "contains", "value": "row-9", "ignore_case": true}]}));
    s.send(json!({"id": 3, "cmd": "cancel", "target": 2}));
    let mut filter = None;
    let mut cancel = None;
    while filter.is_none() || cancel.is_none() {
        let v = s.json();
        match v["id"].as_u64().unwrap() {
            2 => filter = Some(v),
            3 => cancel = Some(v),
            other => panic!("unexpected id {other}"),
        }
    }
    assert_eq!(cancel.unwrap()["ok"], true);
    let filter = filter.unwrap();
    if filter["ok"] == false {
        assert_eq!(filter["error"]["kind"], "cancelled", "{filter}");
        // Nothing changed: load_all (a no-op) still reports every row matched.
        s.send(json!({"id": 4, "cmd": "load_all"}));
        let r = s.reply(4);
        assert_eq!(r["matched"], r["loaded"], "{r}");
    }
    // The process still answers.
    s.send(json!({"id": 5, "cmd": "filter", "filters": []}));
    assert_eq!(s.reply(5)["ok"], true);
}

#[test]
fn export_over_stdio_sends_progress_then_the_final_reply_and_export_text_answers() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.csv");
    let mut s = Sidecar::start(&[]);
    assert_eq!(s.open(1, &fixture("flat.parquet"))["ok"], true);
    s.send(
        json!({"id": 2, "cmd": "export", "format": "csv", "path": target.to_str().unwrap(),
                  "options": {"header": true}, "overwrite": false}),
    );
    // The first window is one row, so the first frame reports 1 to 5 rows;
    // later frames are rate-limited and may be skipped.
    let first = s.json();
    assert_eq!(first["id"], 2);
    let p = first["progress"].as_u64().unwrap();
    assert!((1..=5).contains(&p), "{first}");
    let mut fin = s.json();
    while fin.get("progress").is_some() {
        assert!(fin["progress"].as_u64().unwrap() > p, "{fin}");
        fin = s.json();
    }
    assert_eq!(fin["ok"], true, "{fin}");
    assert_eq!(fin["rows_written"], 5);
    let text = std::fs::read_to_string(&target).unwrap();
    assert_eq!(fin["bytes"], text.len() as u64);
    assert!(text.starts_with("id,big,score,active,name\n1,"), "{text}");
    s.send(json!({"id": 3, "cmd": "export_text", "format": "csv", "options": {}, "max_rows": 1}));
    let t = s.json();
    assert_eq!(t["id"], 3);
    assert_eq!(t["truncated"], true);
    assert_eq!(
        t["text"],
        text.lines().take(2).collect::<Vec<_>>().join("\n") + "\n"
    );
}
