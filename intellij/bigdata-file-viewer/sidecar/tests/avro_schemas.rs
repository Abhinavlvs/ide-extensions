//! Avro files built in the test: schemas the committed fixtures do not use
//! (multi-type unions, top-level non-record, nanosecond timestamps, empty
//! records) and container files damaged in the ways the row-count scan checks.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use apache_avro::types::{Record, Value};
use apache_avro::{Codec, Schema, Writer};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::limits::PAGE_BUDGET_BYTES;
use bdfv_sidecar::session::Session;
use bdfv_sidecar::testsupport::cells;

fn open(path: &Path) -> Result<Session, ViewerError> {
    Session::open(path, 1000, &AtomicBool::new(false))
}

fn u(idx: u32, v: Value) -> Value {
    Value::Union(idx, Box::new(v))
}

fn text(s: &Session, col: usize) -> Vec<Option<String>> {
    let n = s.info().loaded;
    cells(&s.try_page(0, n, PAGE_BUDGET_BYTES).unwrap())
        .into_iter()
        .map(|r| r[col].clone())
        .collect()
}

fn t(s: &str) -> Option<String> {
    Some(s.to_string())
}

#[test]
fn multi_type_union_is_shown_as_json_text() {
    let schema = Schema::parse_str(
        r#"{"type":"record","name":"U","fields":[{"name":"u","type":["null","string","int",{"type":"long","logicalType":"timestamp-millis"},
        "float","double","boolean","bytes",{"type":"array","items":"int"},{"type":"map","values":"string"},
        {"type":"fixed","name":"F","size":2},{"type":"enum","name":"E","symbols":["A","B"]},
        {"type":"record","name":"R","fields":[{"name":"a","type":"int"}]},
        {"type":"fixed","name":"D","size":2,"logicalType":"decimal","precision":4,"scale":1}]}]}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u.avro");
    let mut w =
        Writer::with_codec(&schema, std::fs::File::create(&path).unwrap(), Codec::Null).unwrap();
    let map: HashMap<String, Value> = [
        ("b".to_string(), Value::String("y".into())),
        ("a".to_string(), Value::String("x".into())),
    ]
    .into();
    let rows = vec![
        u(0, Value::Null),
        u(1, Value::String("a\"b\\c\nd\re\tf\u{1}".into())),
        u(2, Value::Int(7)),
        u(3, Value::TimestampMillis(-5)),
        u(4, Value::Float(1.5)),
        u(5, Value::Double(f64::NAN)),
        u(5, Value::Double(f64::NEG_INFINITY)),
        u(5, Value::Double(2.25)),
        u(6, Value::Boolean(true)),
        u(6, Value::Boolean(false)),
        u(7, Value::Bytes(vec![0xAB])),
        u(8, Value::Array(vec![Value::Int(1), Value::Int(2)])),
        u(9, Value::Map(map)),
        u(10, Value::Fixed(2, vec![1, 2])),
        u(11, Value::Enum(1, "B".into())),
        u(12, Value::Record(vec![("a".into(), Value::Int(3))])),
        u(
            13,
            Value::Decimal(apache_avro::Decimal::new([0x30u8, 0x39]).unwrap()),
        ),
    ];
    for v in rows {
        let mut r = Record::new(&schema).unwrap();
        r.put("u", v);
        w.append_value(r).unwrap();
    }
    w.flush().unwrap();
    let s = open(&path).unwrap();
    assert_eq!(
        text(&s, 0),
        vec![
            None,
            t(r#""a\"b\\c\nd\re\tf\u0001""#),
            t("7"),
            t("-5"),
            t("1.5"),
            t(r#""NaN""#),
            t(r#""-inf""#),
            t("2.25"),
            t("true"),
            t("false"),
            t(r#""0xab""#),
            t("[1,2]"),
            t(r#"{"a":"x","b":"y"}"#),
            t(r#""0x0102""#),
            t(r#""B""#),
            t(r#"{"a":3}"#),
            t(r#""0x3039""#),
        ]
    );
}

#[test]
fn top_level_non_record_schema_becomes_a_value_column() {
    let schema = Schema::parse_str(r#"{"type":"long"}"#).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.avro");
    let mut w =
        Writer::with_codec(&schema, std::fs::File::create(&path).unwrap(), Codec::Null).unwrap();
    for n in [5i64, -1, 5] {
        w.append_value(Value::Long(n)).unwrap();
    }
    w.flush().unwrap();
    let s = open(&path).unwrap();
    assert_eq!(
        s.info().columns,
        vec![("value".to_string(), "Int64".to_string())]
    );
    assert_eq!(text(&s, 0), vec![t("5"), t("-1"), t("5")]);
}

#[test]
fn nanosecond_timestamps_and_empty_records() {
    let schema = Schema::parse_str(
        r#"{"type":"record","name":"N","fields":[
        {"name":"utc","type":{"type":"long","logicalType":"timestamp-nanos"}},
        {"name":"local","type":{"type":"long","logicalType":"local-timestamp-nanos"}},
        {"name":"e","type":["null",{"type":"record","name":"Em","fields":[]}]},
        {"name":"d","type":{"type":"bytes","logicalType":"decimal","precision":50,"scale":2}}]}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("n.avro");
    let mut w =
        Writer::with_codec(&schema, std::fs::File::create(&path).unwrap(), Codec::Null).unwrap();
    for i in 0..2 {
        let mut r = Record::new(&schema).unwrap();
        r.put("utc", Value::TimestampNanos(1_704_067_200_123_456_789));
        r.put(
            "local",
            Value::LocalTimestampNanos(1_704_067_200_123_456_789),
        );
        r.put(
            "e",
            if i == 0 {
                u(0, Value::Null)
            } else {
                u(1, Value::Record(vec![]))
            },
        );
        r.put(
            "d",
            Value::Decimal(apache_avro::Decimal::new([1u8]).unwrap()),
        );
        w.append_value(r).unwrap();
    }
    w.flush().unwrap();
    let s = open(&path).unwrap();
    let rows = cells(&s.try_page(0, 2, PAGE_BUDGET_BYTES).unwrap());
    assert_eq!(rows[0][0], t("2024-01-01T00:00:00.123456789Z"));
    assert_eq!(rows[0][1], t("2024-01-01T00:00:00.123456789"));
    assert_eq!(rows[0][2], None);
    assert_eq!(rows[1][2], t("{}"));
    // Precision 50 does not fit an Arrow decimal; it is kept as text.
    assert_eq!(rows[0][3], t(r#""0x01""#));
}

// --- damaged container files -------------------------------------------------

fn varint(n: i64) -> Vec<u8> {
    let mut z = ((n << 1) ^ (n >> 63)) as u64;
    let mut out = Vec::new();
    loop {
        let b = (z & 0x7F) as u8;
        z >>= 7;
        if z == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

fn bytes_of(v: &[u8]) -> Vec<u8> {
    let mut o = varint(v.len() as i64);
    o.extend_from_slice(v);
    o
}

/// Five blocks of three rows each, flushed one block at a time.
fn multi_block_avro(path: &Path) -> Vec<u8> {
    let schema =
        Schema::parse_str(r#"{"type":"record","name":"B","fields":[{"name":"n","type":"long"}]}"#)
            .unwrap();
    let mut w =
        Writer::with_codec(&schema, std::fs::File::create(path).unwrap(), Codec::Null).unwrap();
    for i in 0..15 {
        let mut r = Record::new(&schema).unwrap();
        r.put("n", i as i64);
        w.append_value(r).unwrap();
        if i % 3 == 2 {
            w.flush().unwrap();
        }
    }
    w.flush().unwrap();
    std::fs::read(path).unwrap()
}

/// Offsets just past each occurrence of the 16-byte sync marker.
fn sync_ends(bytes: &[u8]) -> Vec<usize> {
    // The marker is the last 16 bytes of the file.
    let sync = &bytes[bytes.len() - 16..];
    (0..=bytes.len() - 16)
        .filter(|&i| &bytes[i..i + 16] == sync)
        .map(|i| i + 16)
        .collect()
}

fn corrupt_after(patch: impl FnOnce(&mut Vec<u8>, usize), label: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.avro");
    let mut bytes = multi_block_avro(&path);
    let ends = sync_ends(&bytes);
    assert_eq!(ends.len(), 6, "header plus five blocks");
    patch(&mut bytes, ends[1]); // start of the second block
    std::fs::write(&path, &bytes).unwrap();
    match open(&path) {
        Err(ViewerError::Corrupt(m)) => eprintln!("{label}: {m}"),
        other => panic!("{label}: {:?}", other.map(|s| s.info())),
    }
}

#[test]
fn damaged_block_headers_are_corrupt() {
    corrupt_after(|b, at| b[at] = 0x01, "negative block count");
    corrupt_after(|b, at| b[at..at + 11].fill(0xFF), "varint too long");
    corrupt_after(|b, _| b.truncate(b.len() - 5), "cut inside the last block");
    corrupt_after(
        |b, at| {
            b.truncate(at);
            b.push(0x80); // a varint that never ends
        },
        "file ends inside a block header",
    );
}

#[test]
fn header_map_written_with_a_negative_count_is_read() {
    // Avro allows a map block to be written as -count followed by its byte size.
    let mut entries = Vec::new();
    entries.extend(bytes_of(b"avro.schema"));
    entries.extend(bytes_of(br#""long""#));
    entries.extend(bytes_of(b"avro.codec"));
    entries.extend(bytes_of(b"null"));
    let sync = [7u8; 16];
    let mut f = b"Obj\x01".to_vec();
    f.extend(varint(-2));
    f.extend(varint(entries.len() as i64));
    f.extend(entries);
    f.extend(varint(0));
    f.extend(sync);
    let data: Vec<u8> = [1i64, 2, 3].iter().flat_map(|n| varint(*n)).collect();
    f.extend(varint(3));
    f.extend(varint(data.len() as i64));
    f.extend(data);
    f.extend(sync);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neg.avro");
    std::fs::write(&path, &f).unwrap();
    let s = open(&path).unwrap();
    assert_eq!(s.info().rows, Some(3));
    assert_eq!(text(&s, 0), vec![t("1"), t("2"), t("3")]);
}

#[test]
fn not_an_avro_file_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("a.avro", &b"Obj"[..]),
        ("b.avro", b"hello world, not avro"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert!(
            matches!(open(&path), Err(ViewerError::Corrupt(_))),
            "{name}"
        );
    }
}
