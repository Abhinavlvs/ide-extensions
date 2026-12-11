//! `Server` driven in process: replies for input the binary tests only reach
//! indirectly, and a writer that fails.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use bdfv_sidecar::protocol::{read_frame, write_frame, Server};
use bdfv_sidecar::testsupport::fixture;
use serde_json::{json, Value};

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Shared {
    fn replies(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().clone();
        let mut cur = io::Cursor::new(bytes);
        let mut out = Vec::new();
        while let Ok((kind, p)) = read_frame(&mut cur) {
            if kind == b'J' {
                out.push(serde_json::from_slice(&p).unwrap());
            }
        }
        out
    }
}

struct Broken;
impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn input_that_is_not_a_command_is_rejected_with_id_zero() {
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch("{nope");
    s.dispatch(r#"{"cmd":"page"}"#);
    s.dispatch(&json!({"id": 1, "cmd": "open"}).to_string());
    s.dispatch(&json!({"id": 2, "cmd": "explode"}).to_string());
    s.finish();
    let r = out.replies();
    assert_eq!(r.len(), 4, "{r:?}");
    assert_eq!(
        (r[0]["id"].clone(), r[0]["ok"].clone()),
        (json!(0), json!(false))
    );
    assert_eq!(
        (r[1]["id"].clone(), r[1]["ok"].clone()),
        (json!(0), json!(false))
    );
    assert_eq!(r[2]["error"]["message"], "open needs a path");
    assert_eq!(r[3]["error"]["kind"], "io");
}

#[test]
fn commands_after_finish_are_answered_as_shutting_down() {
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.finish();
    s.dispatch(&json!({"id": 5, "cmd": "page"}).to_string());
    let r = out.replies();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["id"], 5);
    assert_eq!(r[0]["error"]["message"], "sidecar is shutting down");
}

#[test]
fn close_calls_the_exit_hook_after_its_reply() {
    let out = Shared::default();
    let hit = Arc::new(Mutex::new(false));
    let h = hit.clone();
    let s = Server::new(out.clone(), move || *h.lock().unwrap() = true);
    s.dispatch(&json!({"id": 1, "cmd": "close"}).to_string());
    s.finish();
    assert!(*hit.lock().unwrap());
    assert_eq!(out.replies()[0]["ok"], true);
}

#[test]
fn a_broken_stdout_does_not_hang_or_panic() {
    let s = Server::new(Broken, || {});
    s.dispatch(&json!({"id": 1, "cmd": "page"}).to_string());
    s.reject("x");
    s.finish();
}

#[test]
fn load_all_with_nothing_capped_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.parquet");
    std::fs::copy(fixture("flat.parquet"), &path).unwrap();
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&json!({"id": 1, "cmd": "open", "path": path.to_str().unwrap()}).to_string());
    s.dispatch(&json!({"id": 2, "cmd": "load_all"}).to_string());
    s.finish();
    let r = out.replies();
    assert_eq!(r[0]["ok"], true);
    // Everything fits under the cap, so load_all has nothing to do.
    assert_eq!(r[1]["ok"], true);
    assert_eq!(r[1]["capped"], false);
}

#[test]
fn frames_round_trip_and_oversize_is_refused() {
    let mut buf = Vec::new();
    write_frame(&mut buf, b'J', b"{}").unwrap();
    assert_eq!(
        read_frame(&mut io::Cursor::new(buf)).unwrap(),
        (b'J', b"{}".to_vec())
    );
    let err = read_frame(&mut io::Cursor::new(vec![0, 0, 0, 9, b'J', 1])).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}

/// Opens `flat.parquet`, sends `cmds` after it and returns every JSON reply.
fn run_after_open(cmds: &[Value]) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.parquet");
    std::fs::copy(fixture("flat.parquet"), &path).unwrap();
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&json!({"id": 1, "cmd": "open", "path": path.to_str().unwrap()}).to_string());
    for c in cmds {
        s.dispatch(&c.to_string());
    }
    s.finish();
    out.replies()
}

#[test]
fn sort_needs_an_explicit_asc_or_desc_with_a_column() {
    let col = |d: Value| json!({"id": 2, "cmd": "sort", "column": "id", "dir": d});
    for bad in [json!("DESC"), json!("ascending"), json!(""), json!(1)] {
        let r = run_after_open(&[col(bad.clone())]);
        assert_eq!(r[1]["ok"], false, "dir {bad}");
        assert_eq!(r[1]["error"]["kind"], "io");
        assert!(r[1]["error"]["message"].as_str().unwrap().contains("dir"));
    }
    // A missing dir is an error too, not a silent ascending sort.
    let r = run_after_open(&[json!({"id": 2, "cmd": "sort", "column": "id"})]);
    assert_eq!(r[1]["ok"], false);
    // Valid directions, and clearing the sort without one, still work.
    for ok in [
        col(json!("asc")),
        col(json!("desc")),
        json!({"id": 2, "cmd": "sort", "column": null}),
        json!({"id": 2, "cmd": "sort"}),
    ] {
        let r = run_after_open(std::slice::from_ref(&ok));
        assert_eq!(r[1]["ok"], true, "{ok}");
    }
    let r = run_after_open(&[json!({"id": 2, "cmd": "sort", "column": 5, "dir": "asc"})]);
    assert_eq!(r[1]["ok"], false);
}

#[test]
fn page_needs_a_limit_of_at_least_one() {
    for page in [
        json!({"id": 2, "cmd": "page", "offset": 0}),
        json!({"id": 2, "cmd": "page", "offset": 0, "limit": 0}),
        json!({"id": 2, "cmd": "page", "offset": 0, "limit": "5"}),
        json!({"id": 2, "cmd": "page", "offset": 0, "limit": -1}),
        json!({"id": 2, "cmd": "page", "offset": "0", "limit": 5}),
    ] {
        let r = run_after_open(std::slice::from_ref(&page));
        assert_eq!(r[1]["ok"], false, "{page}");
        assert_eq!(r[1]["error"]["kind"], "io");
    }
    // Offset may be left out (first page); limit may not.
    let r = run_after_open(&[json!({"id": 2, "cmd": "page", "limit": 2})]);
    assert_eq!(
        (r[1]["ok"].clone(), r[1]["rows"].clone()),
        (json!(true), json!(2))
    );
}

fn flt(column: &str, op: &str, value: Value) -> Value {
    json!({"column": column, "op": op, "value": value, "value2": null, "ignore_case": false})
}

fn filter_cmd(id: u64, filters: Vec<Value>) -> Value {
    json!({"id": id, "cmd": "filter", "filters": filters})
}

#[test]
fn open_and_load_all_report_matched_equal_to_loaded_without_a_filter() {
    let r = run_after_open(&[json!({"id": 2, "cmd": "load_all"})]);
    assert_eq!(r[0]["matched"], r[0]["loaded"], "{}", r[0]);
    assert_eq!(r[1]["matched"], r[1]["loaded"], "{}", r[1]);
}

#[test]
fn filter_replies_matched_and_loaded_then_pages_the_view() {
    let r = run_after_open(&[
        filter_cmd(2, vec![flt("id", "ge", json!("4"))]),
        json!({"id": 3, "cmd": "load_all"}),
        filter_cmd(4, vec![]),
    ]);
    assert_eq!(r[1]["matched"], 2, "{}", r[1]);
    assert_eq!(r[1]["loaded"], 5);
    // load_all keeps the filter and reports it.
    assert_eq!(r[2]["matched"], 2, "{}", r[2]);
    // An empty list clears the filter.
    assert_eq!(r[3]["matched"], 5, "{}", r[3]);
}

#[test]
fn null_check_and_boolean_operators_need_no_value() {
    let r = run_after_open(&[
        json!({"id": 2, "cmd": "filter", "filters": [{"column": "active", "op": "is_true"}]}),
        json!({"id": 3, "cmd": "filter", "filters": [{"column": "id", "op": "is_null"}]}),
    ]);
    assert_eq!(r[1]["matched"], 3, "{}", r[1]);
    assert_eq!(r[2]["matched"], 0, "{}", r[2]);
}

#[test]
fn malformed_filters_are_io_errors_and_leave_the_state_unchanged() {
    let good = flt("id", "ge", json!("4"));
    let bad: Vec<(&str, Value)> = vec![
        ("no filters", json!({"id": 3, "cmd": "filter"})),
        (
            "filters not an array",
            json!({"id": 3, "cmd": "filter", "filters": {}}),
        ),
        ("entry not an object", filter_cmd(3, vec![json!("x")])),
        (
            "unknown top-level field",
            json!({"id": 3, "cmd": "filter", "filters": [], "extra": 1}),
        ),
        (
            "unknown op",
            filter_cmd(3, vec![flt("id", "like", json!("1"))]),
        ),
        (
            "op not a string",
            filter_cmd(
                3,
                vec![
                    flt("id", "equals", json!("1")),
                    json!({"column": "id", "op": 5, "value": "1"}),
                ],
            ),
        ),
        (
            "missing op",
            filter_cmd(3, vec![json!({"column": "id", "value": "1"})]),
        ),
        (
            "missing column",
            filter_cmd(3, vec![json!({"op": "equals", "value": "1"})]),
        ),
        (
            "column not a string",
            filter_cmd(3, vec![json!({"column": 1, "op": "equals", "value": "1"})]),
        ),
        (
            "numeric value",
            filter_cmd(3, vec![flt("id", "equals", json!(1))]),
        ),
        (
            "bool value",
            filter_cmd(3, vec![flt("id", "equals", json!(true))]),
        ),
        (
            "numeric value2",
            filter_cmd(
                3,
                vec![json!({"column": "id", "op": "between", "value": "1", "value2": 2})],
            ),
        ),
        (
            "missing value",
            filter_cmd(3, vec![json!({"column": "id", "op": "equals"})]),
        ),
        (
            "null value",
            filter_cmd(3, vec![flt("id", "equals", Value::Null)]),
        ),
        (
            "between without value2",
            filter_cmd(
                3,
                vec![json!({"column": "id", "op": "between", "value": "1"})],
            ),
        ),
        (
            "unknown entry field",
            filter_cmd(
                3,
                vec![json!({"column": "id", "op": "equals", "value": "1", "bogus": true})],
            ),
        ),
        (
            "ignore_case not a bool",
            filter_cmd(
                3,
                vec![json!({"column": "id", "op": "equals", "value": "1", "ignore_case": "yes"})],
            ),
        ),
    ];
    for (what, cmd) in bad {
        let r = run_after_open(&[
            filter_cmd(2, vec![good.clone()]),
            cmd,
            json!({"id": 4, "cmd": "load_all"}),
        ]);
        assert_eq!(r[1]["matched"], 2, "{what}");
        assert_eq!(r[2]["ok"], false, "{what}: {}", r[2]);
        assert_eq!(r[2]["error"]["kind"], "io", "{what}");
        // The earlier filter is still in force.
        assert_eq!(r[3]["matched"], 2, "{what}: {}", r[3]);
    }
    // Entry 0 of "op not a string" is valid, so the refusal is for entry 1's op.
    let r = run_after_open(&[filter_cmd(
        3,
        vec![
            flt("id", "equals", json!("1")),
            json!({"column": "id", "op": 5, "value": "1"}),
        ],
    )]);
    let m = r[1]["error"]["message"].as_str().unwrap();
    assert_eq!(m, "filter 1 needs a string op", "{}", r[1]);
}

#[test]
fn filter_without_an_open_file_is_an_io_error() {
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&filter_cmd(1, vec![]).to_string());
    s.finish();
    let r = out.replies();
    assert_eq!(r[0]["error"]["kind"], "io");
}

#[test]
fn a_filter_that_does_not_fit_the_column_is_an_io_error() {
    let r = run_after_open(&[
        filter_cmd(2, vec![flt("id", "ge", json!("4"))]),
        filter_cmd(3, vec![flt("nope", "equals", json!("1"))]),
        filter_cmd(4, vec![flt("id", "equals", json!("abc"))]),
        json!({"id": 5, "cmd": "load_all"}),
    ]);
    assert_eq!(r[2]["error"]["kind"], "io");
    assert_eq!(r[3]["error"]["kind"], "io");
    assert_eq!(r[4]["matched"], 2);
}

// ---------------------------------------------------------------- export

/// Writes `rows` rows (`id`, `name`) to `path` as Parquet.
fn write_rows(path: &std::path::Path, rows: i64, name: impl Fn(i64) -> String) {
    use arrow::array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(0..rows));
    let names: ArrayRef = Arc::new(StringArray::from_iter_values((0..rows).map(name)));
    let b = RecordBatch::try_from_iter([("id", ids), ("name", names)]).unwrap();
    let f = std::fs::File::create(path).unwrap();
    let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), None).unwrap();
    w.write(&b).unwrap();
    w.close().unwrap();
}

/// Opens `source`, sends `cmds` and returns every JSON frame (progress included).
fn serve(source: &std::path::Path, cmds: &[Value]) -> Vec<Value> {
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&json!({"id": 1, "cmd": "open", "path": source.to_str().unwrap()}).to_string());
    for c in cmds {
        s.dispatch(&c.to_string());
    }
    s.finish();
    let r = out.replies();
    assert_eq!(r[0]["ok"], true, "{}", r[0]);
    r
}

fn export_cmd(id: u64, format: &str, path: &std::path::Path, overwrite: bool) -> Value {
    json!({"id": id, "cmd": "export", "format": format, "path": path.to_str().unwrap(),
           "options": {}, "overwrite": overwrite})
}

/// Files in `dir` whose name looks like an export temp file.
fn temp_files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".bdfv-export-"))
        .collect()
}

fn flat_copy(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("flat.parquet");
    std::fs::copy(fixture("flat.parquet"), &path).unwrap();
    path
}

#[test]
fn export_writes_each_format_with_progress_then_the_final_reply() {
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let formats = ["csv", "json", "sql_multi", "sql_single"];
    let cmds: Vec<Value> = formats
        .iter()
        .enumerate()
        .map(|(i, f)| {
            export_cmd(
                10 + i as u64,
                f,
                &dir.path().join(format!("out.{f}")),
                false,
            )
        })
        .collect();
    let r = serve(&src, &cmds);
    for (i, f) in formats.iter().enumerate() {
        let id = 10 + i as u64;
        let mine: Vec<&Value> = r.iter().filter(|v| v["id"] == id).collect();
        let (last, progress) = mine.split_last().unwrap();
        assert!(!progress.is_empty(), "{f}: at least one progress frame");
        let mut prev = 0;
        for p in progress {
            let n = p["progress"].as_u64().expect("progress frame");
            assert!(n >= prev, "{f}: monotonic");
            prev = n;
            // Disjoint from a page reply's keys.
            assert!(p.get("offset").is_none() && p.get("rows").is_none() && p.get("ok").is_none());
        }
        assert_eq!(last["ok"], true, "{f}: {last}");
        assert_eq!(last["rows_written"], 5);
        assert!(prev <= 5);
        let bytes = std::fs::read(dir.path().join(format!("out.{f}"))).unwrap();
        assert_eq!(last["bytes"], bytes.len() as u64, "{f}");
        let golden = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/data/export/flat.parquet.{f}.txt")),
        )
        .unwrap();
        // The goldens use the table name "export"; the protocol defaults it to
        // the stem of the open file.
        let golden = golden.replace("INSERT INTO \"export\"", "INSERT INTO \"flat\"");
        assert_eq!(String::from_utf8(bytes).unwrap(), golden, "{f}");
    }
    assert!(temp_files(dir.path()).is_empty());
}

#[test]
fn export_overwrite_is_refused_then_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let target = dir.path().join("out.csv");
    std::fs::write(&target, "old").unwrap();
    let r = serve(
        &src,
        &[
            export_cmd(2, "csv", &target, false),
            export_cmd(3, "csv", &target, true),
        ],
    );
    let finals: Vec<&Value> = r.iter().filter(|v| v.get("progress").is_none()).collect();
    assert_eq!(finals[1]["error"]["kind"], "io");
    assert!(finals[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("file already exists"));
    assert_eq!(finals[2]["ok"], true, "{}", finals[2]);
    assert!(std::fs::read_to_string(&target).unwrap().starts_with("id,"));
}

#[cfg(unix)]
#[test]
fn export_refuses_the_open_file_links_to_it_and_bad_targets() {
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let before = std::fs::read(&src).unwrap();
    let hard = dir.path().join("hard.parquet");
    std::fs::hard_link(&src, &hard).unwrap();
    let soft = dir.path().join("soft.parquet");
    std::os::unix::fs::symlink(&src, &soft).unwrap();
    let other = dir.path().join("other.csv");
    std::fs::write(&other, "x").unwrap();
    let link = dir.path().join("link.csv");
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let cases = [
        (src.clone(), "open file"),
        (hard, "open file"),
        (soft, "symbolic link"),
        (link, "symbolic link"),
        (sub, "not a regular file"),
        (dir.path().join("missing/out.csv"), "folder does not exist"),
    ];
    let cmds: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (p, _))| export_cmd(2 + i as u64, "csv", p, true))
        .collect();
    let r = serve(&src, &cmds);
    for (i, (p, want)) in cases.iter().enumerate() {
        let v = r.iter().find(|v| v["id"] == 2 + i as u64).unwrap();
        assert_eq!(v["error"]["kind"], "io", "{p:?}: {v}");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(m.contains(want), "{p:?}: {m}");
    }
    assert_eq!(std::fs::read(&src).unwrap(), before);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "x");
    assert!(temp_files(dir.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn export_into_a_read_only_folder_is_a_readable_io_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let ro = dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = serve(&src, &[export_cmd(2, "json", &ro.join("out.json"), false)]);
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r[1]["error"]["kind"], "io", "{}", r[1]);
    let m = r[1]["error"]["message"].as_str().unwrap();
    assert!(m.contains("cannot create a file in"), "{m}");
}

#[test]
fn a_late_sql_nul_error_is_a_typed_io_reply_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("nul.parquet");
    write_rows(&src, 20_000, |i| {
        if i == 19_999 {
            "x\0y".into()
        } else {
            format!("n{i}")
        }
    });
    let target = dir.path().join("out.sql");
    let r = serve(&src, &[export_cmd(2, "sql_multi", &target, false)]);
    let last = r.last().unwrap();
    assert_eq!(last["id"], 2);
    assert_eq!(last["error"]["kind"], "io", "{last}");
    assert!(last["error"]["message"].as_str().unwrap().contains("NUL"));
    assert!(!target.exists());
    assert!(temp_files(dir.path()).is_empty());
}

#[test]
fn cancel_mid_export_reports_cancelled_and_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("big.parquet");
    write_rows(&src, 1_000_000, |i| format!("name number {i}"));
    let target = dir.path().join("out.csv");
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&json!({"id": 1, "cmd": "open", "path": src.to_str().unwrap()}).to_string());
    s.dispatch(&export_cmd(2, "csv", &target, false).to_string());
    // Cancel once the export has written its first window.
    let start = std::time::Instant::now();
    while !out.replies().iter().any(|v| v["id"] == 2) {
        assert!(start.elapsed() < std::time::Duration::from_secs(60));
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    s.dispatch(&json!({"id": 3, "cmd": "cancel", "target": 2}).to_string());
    s.finish();
    let r = out.replies();
    let fin = r
        .iter()
        .find(|v| v["id"] == 2 && v.get("progress").is_none())
        .unwrap();
    assert_eq!(fin["error"]["kind"], "cancelled", "{fin}");
    assert!(!target.exists());
    assert!(temp_files(dir.path()).is_empty());
}

#[test]
fn export_and_export_text_parse_strictly() {
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let p = dir.path().join("o.csv");
    let ps = p.to_str().unwrap();
    let bad = [
        json!({"id": 2, "cmd": "export", "format": "csv", "path": ps, "extra": 1}),
        json!({"id": 2, "cmd": "export", "format": "xml", "path": ps}),
        json!({"id": 2, "cmd": "export", "format": 1, "path": ps}),
        json!({"id": 2, "cmd": "export", "path": ps}),
        json!({"id": 2, "cmd": "export", "format": "csv"}),
        json!({"id": 2, "cmd": "export", "format": "csv", "path": 5}),
        json!({"id": 2, "cmd": "export", "format": "csv", "path": ps, "overwrite": "yes"}),
        json!({"id": 2, "cmd": "export", "format": "csv", "path": ps, "options": []}),
        json!({"id": 2, "cmd": "export", "format": "csv", "path": ps, "options": {"bogus": true}}),
        json!({"id": 2, "cmd": "export", "format": "csv", "path": ps, "options": {"header": 1}}),
        json!({"id": 2, "cmd": "export", "format": "sql_multi", "path": ps, "options": {"rows_per_statement": "9"}}),
        json!({"id": 2, "cmd": "export", "format": "sql_multi", "path": ps, "options": {"rows_per_statement": 0}}),
        json!({"id": 2, "cmd": "export", "format": "sql_multi", "path": ps, "options": {"table_name": 3}}),
        json!({"id": 2, "cmd": "export", "format": "json", "path": ps, "options": {"transpose": true}}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "path": ps}),
        json!({"id": 2, "cmd": "export_text", "format": "tsv"}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "max_rows": -1}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "max_bytes": "8"}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "max_bytes": 0}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "max_bytes": 1u64 << 40}),
        json!({"id": 2, "cmd": "export_text", "format": "csv", "options": {"neutralise_formulas": "no"}}),
    ];
    for cmd in bad {
        let r = serve(&src, std::slice::from_ref(&cmd));
        assert_eq!(r.len(), 2, "{cmd}: {r:?}");
        assert_eq!(r[1]["ok"], false, "{cmd}");
        assert_eq!(r[1]["error"]["kind"], "io", "{cmd}");
        assert!(!p.exists(), "{cmd}");
    }
    assert!(temp_files(dir.path()).is_empty());
}

#[test]
fn export_text_replies_text_and_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let src = flat_copy(&dir);
    let r = serve(
        &src,
        &[
            json!({"id": 2, "cmd": "export_text", "format": "csv", "options": {"header": false}}),
            json!({"id": 3, "cmd": "export_text", "format": "csv", "options": {}, "max_rows": 2}),
            json!({"id": 4, "cmd": "export_text", "format": "json", "max_bytes": 4}),
            json!({"id": 5, "cmd": "export_text", "format": "sql_single", "max_rows": 10, "max_bytes": 1000000}),
        ],
    );
    assert_eq!(r.len(), 5, "no progress frames: {r:?}");
    assert_eq!(r[1]["truncated"], false);
    assert_eq!(r[1]["text"].as_str().unwrap().lines().count(), 5);
    assert_eq!(r[2]["truncated"], true);
    assert_eq!(r[2]["text"].as_str().unwrap().lines().count(), 3);
    assert_eq!(r[3]["truncated"], true);
    assert_eq!(r[3]["text"], "[\n{\"");
    assert_eq!(r[4]["truncated"], false);
    assert!(r[4]["text"]
        .as_str()
        .unwrap()
        .contains("INSERT INTO \"flat\""));
}

#[test]
fn a_second_export_text_supersedes_the_first_by_cancelling_it() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("big.parquet");
    write_rows(&src, 300_000, |i| format!("n{i}"));
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    // The open keeps the worker busy, so both previews are still queued when the
    // cancel arrives.
    s.dispatch(&json!({"id": 1, "cmd": "open", "path": src.to_str().unwrap()}).to_string());
    s.dispatch(
        &json!({"id": 2, "cmd": "export_text", "format": "csv", "max_rows": 10}).to_string(),
    );
    s.dispatch(&json!({"id": 3, "cmd": "cancel", "target": 2}).to_string());
    s.dispatch(
        &json!({"id": 4, "cmd": "export_text", "format": "csv", "max_rows": 10}).to_string(),
    );
    s.finish();
    let r = out.replies();
    let by = |id: u64| r.iter().find(|v| v["id"] == id).unwrap();
    assert_eq!(by(1)["ok"], true);
    assert_eq!(by(2)["error"]["kind"], "cancelled", "{}", by(2));
    assert_eq!(by(3)["ok"], true);
    assert_eq!(by(4)["truncated"], true);
    assert_eq!(by(4)["text"].as_str().unwrap().lines().count(), 11);
}

#[test]
fn export_without_an_open_file_is_an_io_error() {
    let out = Shared::default();
    let s = Server::new(out.clone(), || {});
    s.dispatch(&json!({"id": 1, "cmd": "export", "format": "csv", "path": "/x"}).to_string());
    s.dispatch(&json!({"id": 2, "cmd": "export_text", "format": "csv"}).to_string());
    s.finish();
    let r = out.replies();
    assert_eq!(r[0]["error"]["message"], "no file is open");
    assert_eq!(r[1]["error"]["message"], "no file is open");
}
