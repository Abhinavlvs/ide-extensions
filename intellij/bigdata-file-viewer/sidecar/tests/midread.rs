//! A file that is deleted, truncated or replaced after `open` has loaded the
//! first rows: the next read (`load_all`) must end in a typed reply, the
//! already loaded rows must stay readable, and the sidecar must stay alive.
//! Unix only: other platforms refuse to delete a file that is open.
#![cfg(unix)]

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;

use apache_avro::types::Record;
use apache_avro::{Codec, Schema as AvroSchema, Writer};
use arrow::array::{Int64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Schema};
use bdfv_sidecar::protocol::read_frame;
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;
use serde_json::{json, Value};

const ROWS: i64 = 1000;
const CAP: &str = "100";

fn write_parquet(path: &Path, rows: i64, group: usize) {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("name", DataType::Utf8, false),
    ]));
    let b = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from_iter_values(0..rows)),
            Arc::new(StringArray::from_iter_values(
                (0..rows).map(|i| format!("row-{i}")),
            )),
        ],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(group))
        .build();
    let mut w =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, Some(props)).unwrap();
    w.write(&b).unwrap();
    w.close().unwrap();
}

fn write_avro(path: &Path, rows: i64) {
    let schema = AvroSchema::parse_str(
        r#"{"type":"record","name":"R","fields":[{"name":"id","type":"long"},{"name":"name","type":"string"}]}"#,
    )
    .unwrap();
    let mut w =
        Writer::with_codec(&schema, std::fs::File::create(path).unwrap(), Codec::Null).unwrap();
    for i in 0..rows {
        let mut r = Record::new(&schema).unwrap();
        r.put("id", i);
        r.put("name", format!("row-{i}"));
        w.append_value(r).unwrap();
        if i % 50 == 49 {
            w.flush().unwrap(); // end the block
        }
    }
    w.flush().unwrap();
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
}

impl Proc {
    fn start() -> Proc {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bdfv-sidecar"))
            .env("BDFV_CAP_ROWS", CAP)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Proc {
            child,
            stdin,
            out,
            next: 1,
        }
    }

    fn call(&mut self, mut cmd: Value) -> Value {
        let id = self.next;
        self.next += 1;
        cmd["id"] = json!(id);
        writeln!(self.stdin, "{cmd}").unwrap();
        self.stdin.flush().unwrap();
        let (k, p) = read_frame(&mut self.out).expect("reply frame");
        assert_eq!(k, b'J');
        let v: Value = serde_json::from_slice(&p).unwrap();
        assert_eq!(v["id"], id, "{v}");
        if v["ok"] == true && v.get("offset").is_some() {
            let (k, _) = read_frame(&mut self.out).expect("arrow frame");
            assert_eq!(k, b'A');
        }
        v
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // End the sidecar normally so it exits cleanly; kill only if it hangs.
        let _ = writeln!(self.stdin, r#"{{"id":999999,"cmd":"close"}}"#);
        let _ = self.stdin.flush();
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_secs(5) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn kinds_ok(v: &Value) -> bool {
    v["ok"] == true || matches!(v["error"]["kind"].as_str(), Some("corrupt" | "io"))
}

/// Opens `path`, lets `damage` change the file, then runs `load_all`.
fn scenario(path: &Path, damage: impl FnOnce(&Path), must_fail: bool) -> Value {
    let mut p = Proc::start();
    let open = p.call(json!({"cmd": "open", "path": path.to_str().unwrap()}));
    assert_eq!(open["ok"], true, "{open}");
    assert_eq!(
        (open["loaded"].clone(), open["capped"].clone()),
        (json!(100), json!(true))
    );
    damage(path);
    let v = p.call(json!({"cmd": "load_all"}));
    assert!(kinds_ok(&v), "load_all after damage: {v}");
    if must_fail {
        assert_eq!(v["ok"], false, "{v}");
    }
    // Loaded rows are still there, and the sidecar still answers.
    let page = p.call(json!({"cmd": "page", "offset": 0, "limit": 5}));
    assert_eq!(page["ok"], true, "{page}");
    assert_eq!(page["rows"], 5);
    let sort = p.call(json!({"cmd": "sort", "column": "id", "dir": "desc"}));
    assert_eq!(sort["ok"], true, "{sort}");
    assert!(p.child.try_wait().unwrap().is_none(), "sidecar exited");
    v
}

fn files() -> Vec<(&'static str, PathBuf, tempfile::TempDir)> {
    let mut out = Vec::new();
    for ext in ["parquet", "avro"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("data.{ext}"));
        if ext == "parquet" {
            write_parquet(&path, ROWS, 100);
        } else {
            write_avro(&path, ROWS);
        }
        out.push((ext, path, dir));
    }
    out
}

#[test]
fn deleted_file_gives_a_typed_reply_and_keeps_loaded_rows() {
    for (ext, path, _d) in files() {
        let v = scenario(&path, |p| std::fs::remove_file(p).unwrap(), false);
        eprintln!("{ext} deleted: {v}");
        if ext == "parquet" {
            // Parquet reopens the path per row group, so the read must fail.
            assert_eq!(v["error"]["kind"], "io", "{v}");
        }
    }
}

#[test]
fn truncated_file_is_corrupt_or_io() {
    for (ext, path, _d) in files() {
        for keep in [0u64, 1, 50, 2_000] {
            let mut p = Proc::start();
            let o = p.call(json!({"cmd": "open", "path": path.to_str().unwrap()}));
            assert_eq!(o["ok"], true, "{ext}: {o}");
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            let full = f.metadata().unwrap().len();
            f.set_len(keep.min(full / 2)).unwrap();
            let v = p.call(json!({"cmd": "load_all"}));
            assert_eq!(v["ok"], false, "{ext} cut to {keep}: {v}");
            assert!(kinds_ok(&v), "{ext} cut to {keep}: {v}");
            assert_eq!(p.call(json!({"cmd": "page", "limit": 5}))["ok"], true);
            // Put the file back for the next cut.
            if ext == "parquet" {
                write_parquet(&path, ROWS, 100);
            } else {
                write_avro(&path, ROWS);
            }
        }
    }
}

#[test]
fn replaced_file_never_crashes_the_sidecar() {
    for (ext, path, _d) in files() {
        // Same format and columns, different contents and layout.
        for rows in [150, ROWS * 2] {
            let v = scenario(
                &path,
                |p| {
                    let tmp = p.with_extension(format!("new.{ext}"));
                    if ext == "parquet" {
                        write_parquet(&tmp, rows, 37);
                    } else {
                        write_avro(&tmp, rows);
                    }
                    std::fs::rename(&tmp, p).unwrap();
                },
                false,
            );
            eprintln!("{ext} replaced by {rows} rows: {v}");
        }
        // Overwritten in place by plain text.
        let v = scenario(
            &path,
            |p| std::fs::write(p, b"not a data file at all").unwrap(),
            true,
        );
        eprintln!("{ext} replaced by text: {v}");
    }
}

/// Regression: `open` used to read one lookahead row to learn whether the
/// file was capped. For Avro that moved the cursor past the loaded rows, so
/// the next `load_all` re-opened the file and decoded everything again. If
/// the cursor now continues, a file swapped in after `open` is not read: the
/// old file's rows keep coming (it is still open).
#[test]
fn avro_load_all_continues_the_open_decoder_instead_of_restarting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.avro");
    write_avro(&path, ROWS);
    let never = std::sync::atomic::AtomicBool::new(false);
    let mut s = bdfv_sidecar::session::Session::open(&path, 100, &never).unwrap();
    assert!(s.info().capped);
    let other = dir.path().join("other.avro");
    write_avro(&other, 150);
    std::fs::rename(&other, &path).unwrap();
    s.load_all(10_000, &never).unwrap();
    assert_eq!(
        s.info().loaded,
        ROWS as usize,
        "decoder restarted on the new file"
    );
}
