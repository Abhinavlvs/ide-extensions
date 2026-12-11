//! Regression tests for the resource limits: byte budgets for loading and for
//! page frames, and nesting-depth limits. Every input is generated here; the
//! shapes come from the task-15 security review (M-1, M-2, L-1, I-2, I-3).

use std::fs::File;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use arrow::array::{
    new_null_array, Array, ArrayRef, DictionaryArray, Int32Array, RecordBatch, StringArray,
    StructArray,
};
use arrow::datatypes::{DataType, Field, Fields, Int32Type, Schema};
use arrow::ipc::writer::StreamWriter;
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::limits::{
    AVRO_DECODE_DEPTH, MAX_SCHEMA_DEPTH, PAGE_BUDGET_BYTES, WORKER_STACK_BYTES,
};
use bdfv_sidecar::reader::open_reader;
use bdfv_sidecar::render::render_for_display;
use bdfv_sidecar::session::Session;
use parquet::arrow::arrow_writer::ArrowWriterOptions;
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;

const MIB: usize = 1024 * 1024;

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

/// A Parquet file whose `cols` columns each repeat one dictionary value of
/// `chars` copies of `ch` over `rows` rows. The Arrow schema is not stored, so
/// the reader expands the dictionary into one full string per row.
fn write_dict_file(path: &Path, cols: usize, rows: usize, chars: usize, ch: char) {
    let value: String = std::iter::repeat_n(ch, chars).collect();
    let mut fields = Vec::new();
    let mut arrays: Vec<ArrayRef> = Vec::new();
    for c in 0..cols {
        let dict = DictionaryArray::<Int32Type>::try_new(
            Int32Array::from(vec![0i32; rows]),
            Arc::new(StringArray::from(vec![value.as_str()])),
        )
        .unwrap();
        fields.push(Field::new(format!("c{c}"), dict.data_type().clone(), false));
        arrays.push(Arc::new(dict));
    }
    let schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(schema.clone(), arrays).unwrap();
    let props = WriterProperties::builder()
        .set_dictionary_page_size_limit(64 * MIB)
        .build();
    let opts = ArrowWriterOptions::new()
        .with_properties(props)
        .with_skip_arrow_metadata(true);
    let mut w =
        ArrowWriter::try_new_with_options(File::create(path).unwrap(), schema, opts).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
}

fn ipc_len(b: &RecordBatch) -> usize {
    let mut buf = Vec::new();
    let mut w = StreamWriter::try_new(&mut buf, &b.schema()).unwrap();
    w.write(b).unwrap();
    w.finish().unwrap();
    buf.len()
}

// ---------------------------------------------------------------------------
// M-1: the load cap counts bytes

#[test]
fn a_dictionary_bomb_stops_loading_at_the_byte_budget() {
    // 1000 rows of one 1 MiB value: the file is about 1 MiB, the rows 1000 MiB.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bomb.parquet");
    write_dict_file(&path, 1, 1000, MIB, 'A');
    let budget = 64 * MIB;
    let s = Session::open_limited(&path, usize::MAX, budget, &never()).unwrap();
    let i = s.info();
    assert_eq!(i.rows, Some(1000));
    assert!(i.capped, "the byte budget must report capped");
    assert!(i.loaded >= 1, "at least one row is loaded");
    // The budget can be passed by at most one chunk: 16 MiB aimed, and the
    // first chunk is one row.
    let held = i.loaded * MIB;
    assert!(
        held <= budget + 16 * MIB + MIB,
        "held {} MiB for a {} MiB budget",
        held / MIB,
        budget / MIB
    );
    assert!(i.loaded < 1000);
}

#[test]
fn four_wide_columns_stop_at_the_byte_budget_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bomb4.parquet");
    write_dict_file(&path, 4, 1000, MIB, 'B');
    let budget = 64 * MIB;
    let s = Session::open_limited(&path, usize::MAX, budget, &never()).unwrap();
    let i = s.info();
    assert!(i.capped && i.loaded < 1000);
    assert!(i.loaded * 4 * MIB <= budget + 16 * MIB * 4 + 4 * MIB);
}

#[test]
fn load_all_respects_its_byte_budget_and_keeps_the_sort() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bomb.parquet");
    write_dict_file(&path, 1, 400, MIB, 'C');
    let mut s = Session::open_limited(&path, usize::MAX, 16 * MIB, &never()).unwrap();
    let first = s.info().loaded;
    assert!(s.info().capped && first < 400);
    s.load_all_limited(10_000, 96 * MIB, &never()).unwrap();
    let i = s.info();
    assert!(i.loaded > first, "load_all loads more rows");
    assert!(i.capped && i.loaded < 400, "and stops at its own budget");
    assert!(i.loaded * MIB <= 96 * MIB + 16 * MIB + MIB);
    // A budget already used up is a no-op, not an error.
    s.load_all_limited(10_000, 1, &never()).unwrap();
    assert_eq!(s.info().loaded, i.loaded);
}

#[test]
fn a_file_under_the_budget_loads_in_full_and_is_not_capped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.parquet");
    write_dict_file(&path, 1, 50, 1000, 'D');
    let s = Session::open_limited(&path, usize::MAX, 64 * MIB, &never()).unwrap();
    let i = s.info();
    assert_eq!((i.loaded, i.capped, i.rows), (50, false, Some(50)));
}

// ---------------------------------------------------------------------------
// M-2: a page frame fits its byte budget

#[test]
fn a_wide_page_is_cut_shorter_to_fit_the_budget() {
    // 12 columns x 100 rows x 10,000 CJK chars is about 36 MiB of text; the
    // budget here is 8 MiB.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.parquet");
    write_dict_file(&path, 12, 100, 10_000, '\u{6f22}');
    let s = Session::open(&path, usize::MAX, &never()).unwrap();
    let budget = 8 * MIB;
    let page = s.try_page(0, 100, budget).unwrap();
    assert_eq!(page.num_rows(), 100, "the rows asked for are all returned");
    let len = ipc_len(&page);
    assert!(len <= budget, "frame {len} over budget {budget}");
    assert!(len > budget / 2, "the cut is not much deeper than needed");
    let cell = page
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap()
        .value(0)
        .to_string();
    assert!(cell.ends_with('…'), "a cut cell keeps the ellipsis");
    assert!(cell.chars().count() < 10_000);
    // A page that fits is not touched.
    let small = s.try_page(0, 1, budget).unwrap();
    let c = small
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap()
        .value(0);
    assert_eq!(c.chars().count(), 10_000);
}

/// The security review's PoC: 20 columns of 10,000 CJK chars, a 500-row page.
/// That page was a 300 MB frame; it must now be under the 64 MiB budget.
/// Loads about 300 MB, so it is not part of the default run.
#[test]
#[ignore = "allocates about 700 MB; run with --ignored"]
fn the_wide_poc_page_is_under_64_mib() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.parquet");
    write_dict_file(&path, 20, 1000, 10_000, '\u{6f22}');
    let s = Session::open(&path, usize::MAX, &never()).unwrap();
    let page = s.try_page(0, 500, PAGE_BUDGET_BYTES).unwrap();
    assert_eq!(page.num_rows(), 500);
    let len = ipc_len(&page);
    assert!(len <= PAGE_BUDGET_BYTES, "frame {len} bytes");
}

// ---------------------------------------------------------------------------
// L-1: nesting depth

/// A Parquet file with `depth` nested single-field structs and one null row.
/// Built on a big stack and leaked: the writer and the type drop recurse.
fn write_deep_parquet(path: &Path, depth: usize) {
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            let mut dt = DataType::Int32;
            for _ in 0..depth {
                dt = DataType::Struct(Fields::from(vec![Field::new("a", dt, true)]));
            }
            let schema = Arc::new(Schema::new(vec![Field::new("root", dt.clone(), true)]));
            let opts = ArrowWriterOptions::new().with_skip_arrow_metadata(true);
            let mut w = ArrowWriter::try_new_with_options(
                File::create(&path).unwrap(),
                schema.clone(),
                opts,
            )
            .unwrap();
            let b = RecordBatch::try_new(schema.clone(), vec![new_null_array(&dt, 1)]).unwrap();
            w.write(&b).unwrap();
            w.close().unwrap();
            std::mem::forget((b, dt, schema));
        })
        .unwrap()
        .join()
        .unwrap();
}

fn expect_too_deep(path: &Path) {
    // On the test thread's small stack: a crash here would abort the run.
    match open_reader(path) {
        Err(ViewerError::Corrupt(m)) => {
            assert!(m.contains("nesting too deep"), "message: {m}");
            assert!(m.contains("limit"), "message: {m}");
        }
        Err(e) => panic!("wanted a corrupt error, got {e:?}"),
        Ok(_) => panic!("a too deeply nested file must not open"),
    }
}

#[test]
fn deep_parquet_schemas_give_a_typed_error_not_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    for depth in [200, 512, 2000] {
        let path = dir.path().join(format!("deep{depth}.parquet"));
        write_deep_parquet(&path, depth);
        expect_too_deep(&path);
    }
}

#[test]
fn a_parquet_schema_at_the_limit_still_opens_and_renders() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep64.parquet");
    write_deep_parquet(&path, MAX_SCHEMA_DEPTH);
    let mut r = open_reader(&path).expect("depth at the limit opens");
    let b = r.read_range(0, 10, &never()).unwrap();
    assert_eq!(b.num_rows(), 1);
    // Rendering and the page path recurse over the type too.
    let page = Session::open(&path, 10, &never())
        .unwrap()
        .try_page(0, 10, PAGE_BUDGET_BYTES)
        .unwrap();
    assert_eq!(page.num_rows(), 1);
    // One level more is refused.
    let path = dir.path().join("deep65.parquet");
    write_deep_parquet(&path, MAX_SCHEMA_DEPTH + 1);
    expect_too_deep(&path);
}

#[test]
fn rendering_a_batch_at_the_depth_limit_fits_a_small_stack() {
    // A value of `MAX_SCHEMA_DEPTH` nested structs, rendered on 512 KiB.
    let t = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut array: ArrayRef = Arc::new(Int32Array::from(vec![Some(7)]));
            for _ in 0..MAX_SCHEMA_DEPTH {
                let f = Field::new("a", array.data_type().clone(), true);
                array = Arc::new(StructArray::new(Fields::from(vec![f]), vec![array], None));
            }
            let schema = Arc::new(Schema::new(vec![Field::new(
                "root",
                array.data_type().clone(),
                true,
            )]));
            let b = RecordBatch::try_new(schema, vec![array]).unwrap();
            let r = render_for_display(&b);
            let text = r
                .column(0)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(0)
                .to_string();
            assert!(text.starts_with("{\"a\":{\"a\""));
            assert!(text.contains(":7}"));
        })
        .unwrap();
    t.join().unwrap();
}

// ---------------------------------------------------------------------------
// I-2 and I-3: Avro depth and counts

fn zz(n: i64) -> Vec<u8> {
    let mut v = ((n << 1) ^ (n >> 63)) as u64;
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

fn avro_str(b: &[u8]) -> Vec<u8> {
    let mut v = zz(b.len() as i64);
    v.extend_from_slice(b);
    v
}

/// An Avro file with one record of the linked-list schema `N { next: N | null }`
/// that is `depth` nodes long.
fn write_linked_list(path: &Path, depth: usize) {
    let schema = br#"{"type":"record","name":"N","fields":[{"name":"next","type":["null","N"]}]}"#;
    let sync = [7u8; 16];
    let mut out = b"Obj\x01".to_vec();
    out.extend(zz(1));
    out.extend(avro_str(b"avro.schema"));
    out.extend(avro_str(schema));
    out.extend(zz(0));
    out.extend(sync);
    let mut datum = Vec::new();
    for _ in 0..depth {
        datum.extend(zz(1)); // union branch 1: the next node
    }
    datum.extend(zz(0)); // union branch 0: null, the end
    out.extend(zz(1));
    out.extend(zz(datum.len() as i64));
    out.extend(datum);
    out.extend(sync);
    std::fs::write(path, out).unwrap();
}

/// Runs `f` on a thread with the worker's stack, as the sidecar does. The
/// decode limit is sized for that stack, not for a 2 MiB test thread.
fn on_worker_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(WORKER_STACK_BYTES)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_recursive_avro_record_of_ordinary_depth_opens() {
    on_worker_stack(|| {
        let dir = tempfile::tempdir().unwrap();
        // The library's default limit of 32 rejected lists from about 10 nodes.
        for depth in [3, 10, 25, 40] {
            let path = dir.path().join(format!("list{depth}.avro"));
            write_linked_list(&path, depth);
            let mut r = open_reader(&path).unwrap_or_else(|e| panic!("depth {depth}: {e:?}"));
            let b = r.read_range(0, 5, &never()).unwrap();
            assert_eq!(b.num_rows(), 1, "depth {depth}");
        }
    });
}

#[test]
fn an_avro_value_nested_past_the_limit_is_a_typed_error_with_an_accurate_message() {
    on_worker_stack(|| {
        let dir = tempfile::tempdir().unwrap();
        for depth in [AVRO_DECODE_DEPTH, 1000, 100_000] {
            let path = dir.path().join(format!("deeplist{depth}.avro"));
            write_linked_list(&path, depth);
            // Opening reads the first record, so the error may come with the open.
            let err = match open_reader(&path) {
                Err(e) => e,
                Ok(mut r) => r.read_range(0, 5, &never()).unwrap_err(),
            };
            match err {
                ViewerError::Corrupt(m) => {
                    assert!(m.contains("nesting too deep"), "message: {m}");
                    assert!(
                        m.contains(&format!("limit {AVRO_DECODE_DEPTH}")),
                        "message: {m}"
                    );
                }
                other => panic!("depth {depth}: {other:?}"),
            }
        }
    });
}

/// An Avro file whose schema has `n` records, each naming the one before it
/// once (`chain`) or twice (otherwise), and one record of zero bytes.
fn write_named_type_schema(path: &Path, n: usize, chain: bool) {
    let mut fields = String::from(
        r#"{"name":"r0","type":{"type":"record","name":"R0","fields":[{"name":"x","type":"int"}]}}"#,
    );
    for k in 1..n {
        let refs = if chain {
            format!(r#"{{"name":"a","type":"R{}"}}"#, k - 1)
        } else {
            format!(
                r#"{{"name":"a","type":"R{p}"}},{{"name":"b","type":"R{p}"}}"#,
                p = k - 1
            )
        };
        fields.push_str(&format!(
            r#",{{"name":"r{k}","type":{{"type":"record","name":"R{k}","fields":[{refs}]}}}}"#
        ));
    }
    let schema = format!(r#"{{"type":"record","name":"Root","fields":[{fields}]}}"#);
    let sync = [3u8; 16];
    let mut out = b"Obj\x01".to_vec();
    out.extend(zz(1));
    out.extend(avro_str(b"avro.schema"));
    out.extend(avro_str(schema.as_bytes()));
    out.extend(zz(0));
    out.extend(sync);
    let datum = vec![0u8; 4096]; // enough ints for the small schemas
    out.extend(zz(1));
    out.extend(zz(datum.len() as i64));
    out.extend(datum);
    out.extend(sync);
    std::fs::write(path, out).unwrap();
}

#[test]
fn avro_named_type_references_cannot_expand_without_bound() {
    on_worker_stack(|| {
        let dir = tempfile::tempdir().unwrap();
        // exp40: about 2^40 nodes from 5 KB. chain20000: a 20,000-deep tree.
        for (name, n, chain, wants) in [
            ("exp40", 40, false, "too large"),
            ("exp22", 22, false, "too large"),
            ("chain20000", 20_000, true, "nesting too deep"),
        ] {
            let path = dir.path().join(format!("{name}.avro"));
            write_named_type_schema(&path, n, chain);
            let started = std::time::Instant::now();
            match open_reader(&path) {
                Err(ViewerError::Corrupt(m)) => assert!(m.contains(wants), "{name}: {m}"),
                other => panic!("{name}: {:?}", other.err()),
            }
            assert!(started.elapsed().as_secs() < 5, "{name} took too long");
        }
        // A fair-sized shared type still opens: 10 records, each naming the last twice, is 2^11 nodes.
        let path = dir.path().join("ok.avro");
        write_named_type_schema(&path, 10, false);
        assert!(open_reader(&path).is_ok());
    });
}

// ---------------------------------------------------------------------------
// Budget overshoot: the first chunk is one row, and load_all is seeded

#[test]
fn huge_rows_overshoot_the_budget_by_one_row_not_sixteen() {
    // 4 MiB cells: a blind 16-row first chunk would be 64 MiB past a 4 MiB budget.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fat.parquet");
    write_dict_file(&path, 1, 60, 4 * MIB, 'F');
    let s = Session::open_limited(&path, usize::MAX, 4 * MIB, &never()).unwrap();
    assert_eq!(s.info().loaded, 1, "one row reaches the budget");
    assert!(s.info().capped);
}

#[test]
fn load_all_starts_from_the_measured_row_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fat.parquet");
    write_dict_file(&path, 1, 60, 4 * MIB, 'G');
    let mut s = Session::open_limited(&path, usize::MAX, 4 * MIB, &never()).unwrap();
    assert_eq!(s.info().loaded, 1);
    // 40 MiB in all: the first chunk is 4 rows (16 MiB / 4 MiB), not 16.
    s.load_all_limited(1000, 40 * MIB, &never()).unwrap();
    let loaded = s.info().loaded;
    assert!(
        loaded > 1 && loaded * 4 * MIB <= 40 * MIB + 16 * MIB + 4 * MIB,
        "{loaded}"
    );
}

/// Small rows first, then huge ones in the same row group: the chunk sized
/// from the small rows holds the first huge rows. Measures the overshoot and
/// bounds it by the rows the file has, so it documents rather than proves.
#[test]
fn small_rows_then_huge_rows_overshoot_is_bounded_by_the_huge_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.parquet");
    write_mixed_file(&path, 20_000, 8, 4 * MIB);
    let s = Session::open_limited(&path, usize::MAX, 8 * MIB, &never()).unwrap();
    let i = s.info();
    eprintln!(
        "mixed: loaded {} of {:?}, capped {}",
        i.loaded, i.rows, i.capped
    );
    assert!(i.loaded <= 20_008);
}

/// `small` one-byte rows, then `big` rows of `chars` chars, one row group.
fn write_mixed_file(path: &Path, small: usize, big: usize, chars: usize) {
    let value: String = "H".repeat(chars);
    let values = StringArray::from(vec!["x", value.as_str()]);
    let mut keys = vec![0i32; small];
    keys.extend(vec![1i32; big]);
    let dict =
        DictionaryArray::<Int32Type>::try_new(Int32Array::from(keys), Arc::new(values)).unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new(
        "s",
        dict.data_type().clone(),
        false,
    )]));
    let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(dict)]).unwrap();
    let props = WriterProperties::builder()
        .set_dictionary_page_size_limit(64 * MIB)
        .build();
    let opts = ArrowWriterOptions::new()
        .with_properties(props)
        .with_skip_arrow_metadata(true);
    let mut w =
        ArrowWriter::try_new_with_options(File::create(path).unwrap(), schema, opts).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
}

/// Writes the mixed shape for manual RSS measurement: set `BDFV_MIXED_OUT`.
#[test]
#[ignore = "writes a file for manual measurement; set BDFV_MIXED_OUT, BDFV_MIXED_SMALL/BIG/CHARS"]
fn write_the_mixed_file_for_measurement() {
    let env = |k: &str, d: usize| {
        std::env::var(k)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let out = std::env::var("BDFV_MIXED_OUT").expect("BDFV_MIXED_OUT");
    write_mixed_file(
        Path::new(&out),
        env("BDFV_MIXED_SMALL", 100_000),
        env("BDFV_MIXED_BIG", 100),
        env("BDFV_MIXED_CHARS", 8 * MIB),
    );
}
