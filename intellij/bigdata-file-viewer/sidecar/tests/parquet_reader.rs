use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::{Array, Int32Array, RecordBatch};
use arrow::datatypes::{DataType, Field, Schema};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::parquet_reader::ParquetReader;
use bdfv_sidecar::reader::open_reader;
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(name)
}

fn open_err(name: &str) -> ViewerError {
    match open_reader(&fixture(name)) {
        Ok(_) => panic!("expected error opening {name}"),
        Err(e) => e,
    }
}

/// 100 rows of ids 0..100 in row groups of 10.
fn multi_group_file(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("multi.parquet");
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int32, false)]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(Int32Array::from_iter_values(0..100))],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(10))
        .build();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, Some(props)).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    path
}

#[test]
fn flat_parquet_schema_and_count() {
    let r = open_reader(&fixture("flat.parquet")).unwrap();
    assert_eq!(r.format_name(), "parquet");
    assert_eq!(r.schema().fields().len(), 5);
    assert_eq!(r.row_count(), Some(5));
}

#[test]
fn read_range_returns_requested_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = open_reader(&multi_group_file(&dir)).unwrap();
    assert_eq!(r.row_count(), Some(100));
    let cancel = AtomicBool::new(false);
    let b = r.read_range(15, 30, &cancel).unwrap();
    let ids = b.column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(ids.values().to_vec(), (15..45).collect::<Vec<i32>>());
    // past the end is clamped, beyond the end is empty
    assert_eq!(r.read_range(95, 50, &cancel).unwrap().num_rows(), 5);
    assert_eq!(r.read_range(500, 10, &cancel).unwrap().num_rows(), 0);
}

#[test]
fn corrupt_parquet_is_corrupt_error() {
    assert_eq!(open_err("corrupt.parquet").kind(), "corrupt");
}

#[test]
fn empty_parquet_is_empty_error() {
    assert_eq!(open_err("empty.parquet"), ViewerError::Empty);
}

#[test]
fn unsupported_codec_is_unsupported_error() {
    assert_eq!(
        open_err("unsupported_codec.parquet").kind(),
        "unsupported_codec"
    );
}

#[test]
fn cancel_flag_returns_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = open_reader(&multi_group_file(&dir)).unwrap();
    let cancel = AtomicBool::new(false);
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(r.read_range(0, 50, &cancel), Err(ViewerError::Cancelled));
}

#[test]
fn unknown_extension_is_error_not_panic() {
    assert!(open_reader(&PathBuf::from("x.csv")).is_err());
    assert!(open_reader(&PathBuf::from("x.txt")).is_err());
    assert!(open_reader(&PathBuf::from("noext")).is_err());
}

#[test]
fn zero_limit_and_past_end_return_empty_with_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = open_reader(&multi_group_file(&dir)).unwrap();
    let cancel = AtomicBool::new(false);
    let b = r.read_range(10, 0, &cancel).unwrap();
    assert_eq!(b.num_rows(), 0);
    assert_eq!(b.schema(), r.schema());
    let b = r.read_range(100, 5, &cancel).unwrap();
    assert_eq!(b.num_rows(), 0);
    assert_eq!(b.schema(), r.schema());
}

#[test]
fn cancel_set_before_empty_request_still_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = open_reader(&multi_group_file(&dir)).unwrap();
    let cancel = AtomicBool::new(true);
    assert_eq!(r.read_range(0, 0, &cancel), Err(ViewerError::Cancelled));
    assert_eq!(r.read_range(1000, 5, &cancel), Err(ViewerError::Cancelled));
}

#[test]
fn cancel_mid_read_stops_between_groups() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = ParquetReader::open(&multi_group_file(&dir)).unwrap();
    let cancel = AtomicBool::new(false);
    let mut groups_done = 0;
    let res = r.read_range_observed(0, 100, &cancel, &mut |_| {
        groups_done += 1;
        if groups_done == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(res, Err(ViewerError::Cancelled));
    assert_eq!(groups_done, 2, "no group may be decoded after cancel");
}

#[test]
fn corrupt_data_page_is_corrupt_not_unsupported_codec() {
    let dir = tempfile::tempdir().unwrap();
    // Snappy-compressed so a damaged page fails inside the decompressor.
    let path = dir.path().join("snappy.parquet");
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int32, false)]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(Int32Array::from_iter_values(0..1000))],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_compression(parquet::basic::Compression::SNAPPY)
        .build();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, Some(props)).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    // Footer stays intact; wreck the start of the data region (after the 4-byte magic).
    for b in bytes.iter_mut().skip(4).take(64) {
        *b ^= 0xFF;
    }
    std::fs::write(&path, &bytes).unwrap();
    let mut r = open_reader(&path).unwrap();
    let err = r.read_range(0, 10, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(err.kind(), "corrupt", "got {err:?}");
}

// ---------------------------------------------------------------------------
// ZSTD

use bdfv_sidecar::session::Session;
use bdfv_sidecar::sort::Dir;
use bdfv_sidecar::testsupport::cells;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::EnabledStatistics;

fn read_all(path: &std::path::Path) -> RecordBatch {
    let mut r = open_reader(path).unwrap();
    let n = r.row_count().unwrap() as usize;
    r.read_range(0, n, &AtomicBool::new(false)).unwrap()
}

#[test]
fn zstd_fixture_decodes_to_the_same_values_as_uncompressed() {
    let zstd = read_all(&fixture("zstd.parquet"));
    assert_eq!(zstd.num_rows(), 6);
    assert_eq!(zstd.num_columns(), 6);
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.parquet");
    let mut w = ArrowWriter::try_new(File::create(&plain).unwrap(), zstd.schema(), None).unwrap();
    w.write(&zstd).unwrap();
    w.close().unwrap();
    let back = read_all(&plain);
    assert_eq!(zstd.schema(), back.schema());
    assert_eq!(cells(&zstd), cells(&back));
    // Spot checks, including nulls and nested values.
    let rows = cells(&zstd);
    assert_eq!(rows[0][1].as_deref(), Some("gamma"));
    assert_eq!(rows[1][2], None);
    assert_eq!(rows[2][3].as_deref(), Some("-1.0"));
}

#[test]
fn zstd_fixture_sorts_through_a_session() {
    let mut s = Session::open(&fixture("zstd.parquet"), 1000, &AtomicBool::new(false)).unwrap();
    assert_eq!(s.info().rows, Some(6));
    let names = |s: &Session| -> Vec<String> {
        let page = s.try_page(0, 10, usize::MAX).unwrap();
        cells(&page)
            .into_iter()
            .map(|r| r[1].clone().unwrap())
            .collect()
    };
    s.sort(Some(("id", Dir::Asc))).unwrap();
    assert_eq!(
        names(&s),
        ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"]
    );
    s.sort(Some(("name", Dir::Desc))).unwrap();
    assert_eq!(
        names(&s),
        ["zeta", "gamma", "epsilon", "delta", "beta", "alpha"]
    );
    s.sort(None).unwrap();
    assert_eq!(names(&s)[0], "gamma");
}

/// One Int64 column, ZSTD, one plain data page: no dictionary, no statistics.
fn zstd_single_page_file(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("one-page.parquet");
    let schema = Arc::new(Schema::new(vec![Field::new("v", DataType::Int64, false)]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(arrow::array::Int64Array::from_iter_values(
            0..5000,
        ))],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_dictionary_enabled(false)
        .set_statistics_enabled(EnabledStatistics::None)
        .build();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, Some(props)).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    path
}

/// Replaces the uncompressed size in the first page header (field 2, an i32
/// as a zigzag varint) with `size`, growing the header. The footer still
/// points at the start of the page, so this is a page that lies about its size.
fn claim_uncompressed_size(path: &std::path::Path, size: i32) {
    let mut b = std::fs::read(path).unwrap();
    // Header at byte 4: field 1 (type) = 0x15 <v>, field 2 = 0x15 <varint>.
    assert_eq!(b[4], 0x15, "type field");
    assert_eq!(b[6], 0x15, "uncompressed size field");
    let mut end = 7;
    while b[end] & 0x80 != 0 {
        end += 1;
    }
    end += 1;
    let mut z = ((size << 1) ^ (size >> 31)) as u32;
    let mut v = Vec::new();
    while z >= 0x80 {
        v.push((z as u8 & 0x7F) | 0x80);
        z >>= 7;
    }
    v.push(z as u8);
    b.splice(7..end, v);
    std::fs::write(path, b).unwrap();
}

#[test]
fn a_page_claiming_an_absurd_uncompressed_size_is_refused_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = zstd_single_page_file(&dir);
    // Control: the unpatched file reads.
    assert_eq!(read_all(&path).num_rows(), 5000);
    for size in [i32::MAX, 1 << 30, 256 * 1024 * 1024 + 1] {
        let bad = dir.path().join(format!("bad-{size}.parquet"));
        std::fs::copy(&path, &bad).unwrap();
        claim_uncompressed_size(&bad, size);
        let mut r = open_reader(&bad).unwrap();
        let err = r.read_range(0, 10, &AtomicBool::new(false)).unwrap_err();
        match err {
            ViewerError::Corrupt(m) => assert!(m.contains("over the"), "{m}"),
            other => panic!("size {size}: {other:?}"),
        }
    }
}

#[test]
fn a_page_at_the_size_cap_passes_the_header_check() {
    // The cap is on the claim, so a claim at the cap gets past the header
    // check and fails later as a size mismatch, still Corrupt.
    let dir = tempfile::tempdir().unwrap();
    let path = zstd_single_page_file(&dir);
    claim_uncompressed_size(&path, 256 * 1024 * 1024);
    let mut r = open_reader(&path).unwrap();
    match r.read_range(0, 10, &AtomicBool::new(false)) {
        Err(ViewerError::Corrupt(m)) => assert!(!m.contains("over the"), "{m}"),
        other => panic!("{other:?}"),
    }
}
