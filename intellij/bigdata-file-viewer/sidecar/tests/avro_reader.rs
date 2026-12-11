use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use arrow::array::{Array, AsArray, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Int32Type, Int64Type};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::reader::open_reader;
use bdfv_sidecar::render::render_for_display;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(name)
}

fn open_err(path: &std::path::Path) -> ViewerError {
    match open_reader(path) {
        Ok(_) => panic!("expected error opening {}", path.display()),
        Err(e) => e,
    }
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

fn text(b: &RecordBatch, name: &str) -> Vec<Option<String>> {
    let a = b
        .column_by_name(name)
        .unwrap()
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap_or_else(|| panic!("{name} is not Utf8"));
    (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                None
            } else {
                Some(a.value(i).to_string())
            }
        })
        .collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn avro_flat_schema_and_rows() {
    let mut r = open_reader(&fixture("flat.avro")).unwrap();
    assert_eq!(r.format_name(), "avro");
    let schema = r.schema();
    let types: Vec<_> = schema
        .fields()
        .iter()
        .map(|f| f.data_type().clone())
        .collect();
    assert_eq!(
        types,
        vec![
            DataType::Int32,
            DataType::Int64,
            DataType::Float64,
            DataType::Boolean,
            DataType::Utf8
        ]
    );
    let b = r.read_range(0, 100, &no_cancel()).unwrap();
    assert_eq!(b.num_rows(), 5);
    assert_eq!(b.column(0).as_primitive::<Int32Type>().value(4), 5);
    assert_eq!(
        b.column(1).as_primitive::<Int64Type>().value(0),
        10_000_000_000
    );
    assert_eq!(b.column(4).as_string::<i32>().value(2), "gamma");

    // Window and backwards re-read.
    let w = r.read_range(1, 2, &no_cancel()).unwrap();
    assert_eq!(w.num_rows(), 2);
    assert_eq!(w.column(4).as_string::<i32>().value(0), "beta");
    let again = r.read_range(0, 1, &no_cancel()).unwrap();
    assert_eq!(again.column(4).as_string::<i32>().value(0), "alpha");
}

#[test]
fn avro_read_range_edges() {
    let mut r = open_reader(&fixture("flat.avro")).unwrap();
    assert_eq!(r.read_range(0, 0, &no_cancel()).unwrap().num_rows(), 0);
    assert_eq!(r.read_range(99, 10, &no_cancel()).unwrap().num_rows(), 0);
    assert_eq!(r.read_range(3, 10, &no_cancel()).unwrap().num_rows(), 2);
    assert_eq!(
        r.read_range(0, 0, &no_cancel()).unwrap().schema(),
        r.schema()
    );
}

#[test]
fn avro_nested_enum_union_render_as_text() {
    let mut r = open_reader(&fixture("nested.avro")).unwrap();
    let b = r.read_range(0, 10, &no_cancel()).unwrap();
    assert_eq!(b.num_rows(), 3);
    let d = render_for_display(&b);
    assert_eq!(
        text(&d, "address"),
        vec![
            s(r#"{"city":"Paris","zip":75001}"#),
            s(r#"{"city":"Berlin","zip":10115}"#),
            s(r#"{"city":"Tokyo","zip":1000001}"#)
        ]
    );
    assert_eq!(
        text(&d, "orders"),
        vec![
            s(r#"[{"sku":"A-1","qty":1},{"sku":"B-2","qty":5}]"#),
            s("[]"),
            s(r#"[{"sku":"C-3","qty":2}]"#)
        ]
    );
    assert_eq!(
        text(&d, "tags"),
        vec![s(r#"{"a":1,"b":2}"#), s(r#"{"c":3}"#), s("{}")]
    );
    assert_eq!(text(&d, "choice"), vec![None, s(r#""text""#), s("42")]);
    assert_eq!(text(&d, "color"), vec![s("RED"), s("GREEN"), s("BLUE")]);
    // id stays an integer column.
    assert_eq!(d.schema().field(0).data_type(), &DataType::Int32);
}

#[test]
fn avro_nullable_nulls_stay_null() {
    let mut r = open_reader(&fixture("nullable.avro")).unwrap();
    let b = r.read_range(0, 10, &no_cancel()).unwrap();
    assert_eq!(b.num_rows(), 4);
    assert_eq!(b.column_by_name("id").unwrap().null_count(), 2);
    assert_eq!(b.column_by_name("all_null").unwrap().null_count(), 4);
    assert_eq!(
        b.column_by_name("id").unwrap().data_type(),
        &DataType::Int32
    );
}

#[test]
fn avro_logical_types_render() {
    let mut r = open_reader(&fixture("logical.avro")).unwrap();
    let b = r.read_range(0, 10, &no_cancel()).unwrap();
    let d = render_for_display(&b);
    assert_eq!(text(&d, "price"), vec![s("123.45"), s("-2.50"), s("0.00")]);
    assert_eq!(
        text(&d, "day"),
        vec![s("2024-01-01"), s("1970-01-01"), s("2000-02-29")]
    );
    assert_eq!(
        text(&d, "ts_ms"),
        vec![
            s("2024-01-01T00:00:00.123Z"),
            s("1970-01-01T00:00:00Z"),
            s("2000-02-29T00:00:00Z")
        ]
    );
    assert_eq!(
        text(&d, "ts_us"),
        vec![
            s("2024-01-01T00:00:00.123456Z"),
            s("1970-01-01T00:00:00Z"),
            s("2000-02-29T00:00:00.000001Z")
        ]
    );
    assert_eq!(
        text(&d, "payload"),
        vec![s("0xdeadbeef"), s("0x"), s("0x0001")]
    );
}

#[test]
fn avro_row_count_from_block_headers() {
    let mut r = open_reader(&fixture("flat.avro")).unwrap();
    assert_eq!(r.row_count(), None);
    assert_eq!(r.scan_row_count().unwrap(), Some(5));
    assert_eq!(r.row_count(), Some(5));
    // Reads still work after the scan.
    assert_eq!(r.read_range(4, 10, &no_cancel()).unwrap().num_rows(), 1);
}

#[test]
fn parquet_scan_row_count_defaults_to_known_count() {
    let mut r = open_reader(&fixture("flat.parquet")).unwrap();
    assert_eq!(r.scan_row_count().unwrap(), Some(5));
}

#[test]
fn empty_avro_is_empty_error() {
    assert_eq!(open_err(&fixture("empty.avro")), ViewerError::Empty);
}

#[test]
fn cancelled_before_read() {
    let mut r = open_reader(&fixture("flat.avro")).unwrap();
    let cancel = AtomicBool::new(true);
    assert_eq!(
        r.read_range(0, 2, &cancel).unwrap_err(),
        ViewerError::Cancelled
    );
    cancel.store(false, Ordering::Relaxed);
    assert_eq!(r.read_range(0, 2, &cancel).unwrap().num_rows(), 2);
}

#[test]
fn bad_magic_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.avro");
    std::fs::write(&p, b"this is not an avro file at all").unwrap();
    assert!(matches!(open_err(&p), ViewerError::Corrupt(_)));
}

#[test]
fn missing_file_is_io() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        open_err(&dir.path().join("nope.avro")),
        ViewerError::Io(_)
    ));
}

fn deflate_file(path: &std::path::Path) {
    use apache_avro::types::Record;
    use apache_avro::{Codec, DeflateSettings, Schema, Writer};
    let schema =
        Schema::parse_str(r#"{"type":"record","name":"R","fields":[{"name":"id","type":"int"}]}"#)
            .unwrap();
    let mut w = Writer::with_codec(
        &schema,
        std::fs::File::create(path).unwrap(),
        Codec::Deflate(DeflateSettings::default()),
    )
    .unwrap();
    for i in 0..3 {
        let mut r = Record::new(&schema).unwrap();
        r.put("id", i);
        w.append_value(r).unwrap();
    }
    w.flush().unwrap();
}

#[test]
fn deflate_avro_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("deflate.avro");
    deflate_file(&p);
    let mut r = open_reader(&p).unwrap();
    assert_eq!(r.scan_row_count().unwrap(), Some(3));
    assert_eq!(r.read_range(0, 10, &no_cancel()).unwrap().num_rows(), 3);
}

#[test]
fn unsupported_avro_codec() {
    // Same-length patch of the header's codec value: "deflate" -> "bogus!!".
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bogus.avro");
    deflate_file(&p);
    let mut bytes = std::fs::read(&p).unwrap();
    let pos = bytes
        .windows(7)
        .position(|w| w == b"deflate")
        .expect("codec value");
    bytes[pos..pos + 7].copy_from_slice(b"bogus!!");
    std::fs::write(&p, bytes).unwrap();
    assert!(matches!(open_err(&p), ViewerError::UnsupportedCodec(_)));
}

#[test]
fn truncated_avro_scan_is_corrupt() {
    let bytes = std::fs::read(fixture("flat.avro")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("trunc.avro");
    std::fs::write(&p, &bytes[..bytes.len() - 20]).unwrap();
    match open_reader(&p) {
        Err(e) => assert!(matches!(e, ViewerError::Corrupt(_)), "{e:?}"),
        Ok(mut r) => assert!(matches!(r.scan_row_count(), Err(ViewerError::Corrupt(_)))),
    }
}

/// Writes ids 0..10 as four blocks (3, 3, 3, 1 records) with the given codec.
fn multi_block_file(path: &std::path::Path, codec: apache_avro::Codec) {
    use apache_avro::types::Record;
    use apache_avro::{Schema, Writer};
    let schema =
        Schema::parse_str(r#"{"type":"record","name":"R","fields":[{"name":"id","type":"int"}]}"#)
            .unwrap();
    let mut w = Writer::with_codec(&schema, std::fs::File::create(path).unwrap(), codec).unwrap();
    for i in 0..10 {
        let mut r = Record::new(&schema).unwrap();
        r.put("id", i);
        w.append_value(r).unwrap();
        if i % 3 == 2 || i == 9 {
            w.flush().unwrap();
        }
    }
}

fn check_multi_block(codec: apache_avro::Codec, name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join(name);
    multi_block_file(&p, codec);
    let mut r = open_reader(&p).unwrap();
    assert_eq!(r.row_count(), None);
    assert_eq!(r.scan_row_count().unwrap(), Some(10));
    assert_eq!(r.row_count(), Some(10));
    let ids =
        |b: &RecordBatch| -> Vec<i32> { b.column(0).as_primitive::<Int32Type>().values().to_vec() };
    // Offset inside a later block, spanning a block boundary.
    assert_eq!(ids(&r.read_range(7, 2, &no_cancel()).unwrap()), vec![7, 8]);
    assert_eq!(
        ids(&r.read_range(2, 3, &no_cancel()).unwrap()),
        vec![2, 3, 4]
    );
    assert_eq!(ids(&r.read_range(9, 5, &no_cancel()).unwrap()), vec![9]);
    assert_eq!(
        ids(&r.read_range(0, 10, &no_cancel()).unwrap()),
        (0..10).collect::<Vec<_>>()
    );
}

#[test]
fn multi_block_null_codec() {
    check_multi_block(apache_avro::Codec::Null, "m-null.avro");
}

#[test]
fn multi_block_deflate_codec() {
    check_multi_block(
        apache_avro::Codec::Deflate(apache_avro::DeflateSettings::default()),
        "m-deflate.avro",
    );
}

#[test]
fn multi_block_snappy_codec() {
    check_multi_block(apache_avro::Codec::Snappy, "m-snappy.avro");
}

#[test]
fn all_null_column_renders_as_null_cells() {
    let mut r = open_reader(&fixture("nullable.avro")).unwrap();
    let b = r.read_range(0, 10, &no_cancel()).unwrap();
    let d = render_for_display(&b);
    assert_eq!(text(&d, "all_null"), vec![None, None, None, None]);
}
