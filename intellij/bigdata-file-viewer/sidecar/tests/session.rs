use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, Int64Array, RecordBatch, StringArray};
use arrow::datatypes::{Field, Schema};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::filter::{Filter, Op};
use bdfv_sidecar::limits::PAGE_BUDGET_BYTES;
use bdfv_sidecar::session::Session;
use bdfv_sidecar::sort::Dir;
use parquet::arrow::ArrowWriter;

fn write_ten(dir: &Path) -> PathBuf {
    let path = dir.join("ten.parquet");
    let ids: Vec<i64> = vec![5, 3, 9, 1, 7, 2, 8, 0, 6, 4];
    let names: Vec<String> = ids.iter().map(|i| format!("n{i}")).collect();
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", arrow::datatypes::DataType::Int64, false),
        Field::new("name", arrow::datatypes::DataType::Utf8, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(ids)) as ArrayRef,
            Arc::new(StringArray::from(names)),
        ],
    )
    .unwrap();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, None).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    path
}

fn ids(b: &RecordBatch) -> Vec<i64> {
    let a = b.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    (0..a.len()).map(|i| a.value(i)).collect()
}

#[test]
fn cap_limits_loaded_rows_and_sets_capped() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let s = Session::open(&p, 3, &cancel).unwrap();
    let i = s.info();
    assert_eq!(i.format, "parquet");
    assert_eq!(i.rows, Some(10));
    assert_eq!(i.loaded, 3);
    assert!(i.capped);
    assert_eq!(
        i.columns,
        vec![
            ("id".to_string(), "Int64".to_string()),
            ("name".to_string(), "Utf8".to_string())
        ]
    );
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![5, 3, 9]
    );

    let s = Session::open(&p, 10, &cancel).unwrap();
    assert!(!s.info().capped);
    assert_eq!(s.info().loaded, 10);
}

#[test]
fn load_all_raises_cap_up_to_budget() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &cancel).unwrap();
    s.sort(Some(("id", Dir::Asc))).unwrap();
    s.load_all(6, &cancel).unwrap();
    assert_eq!(s.info().loaded, 6);
    assert!(s.info().capped);
    // sort re-applied over the 6 loaded rows (5,3,9,1,7,2)
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![1, 2, 3, 5, 7, 9]
    );
    s.load_all(100, &cancel).unwrap();
    assert_eq!(s.info().loaded, 10);
    assert!(!s.info().capped);
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        (0..10).collect::<Vec<_>>()
    );
}

#[test]
fn load_all_cancel_leaves_state_unchanged() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    let cancelled = AtomicBool::new(true);
    assert_eq!(s.load_all(10, &cancelled), Err(ViewerError::Cancelled));
    assert_eq!(s.info().loaded, 3);
    assert!(s.info().capped);
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![5, 3, 9]
    );
}

#[test]
fn open_cancelled_and_sort_unknown_column() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancelled = AtomicBool::new(true);
    assert!(matches!(
        Session::open(&p, 3, &cancelled),
        Err(ViewerError::Cancelled)
    ));
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    assert!(matches!(
        s.sort(Some(("zzz", Dir::Asc))),
        Err(ViewerError::Io(_))
    ));
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![5, 3, 9]
    );
}

#[test]
fn sort_none_restores_file_order() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &cancel).unwrap();
    s.sort(Some(("id", Dir::Desc))).unwrap();
    assert_eq!(
        ids(&s.try_page(0, 3, PAGE_BUDGET_BYTES).unwrap()),
        vec![9, 8, 7]
    );
    assert_eq!(
        ids(&s.try_page(8, 5, PAGE_BUDGET_BYTES).unwrap()),
        vec![1, 0]
    );
    s.sort(None).unwrap();
    assert_eq!(
        ids(&s.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![5, 3, 9, 1, 7, 2, 8, 0, 6, 4]
    );
}

#[test]
fn page_past_end_is_empty_with_schema() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let s = Session::open(&p, 4, &cancel).unwrap();
    let b = s.try_page(4, 10, PAGE_BUDGET_BYTES).unwrap();
    assert_eq!(b.num_rows(), 0);
    assert_eq!(b.num_columns(), 2);
    assert_eq!(s.try_page(99, 10, PAGE_BUDGET_BYTES).unwrap().num_rows(), 0);
}

#[test]
fn flat_avro_fixture_opens_with_unknown_or_known_total() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/flat.avro");
    let cancel = AtomicBool::new(false);
    let s = Session::open(&p, 2, &cancel).unwrap();
    assert_eq!(s.info().format, "avro");
    assert_eq!(s.info().loaded, 2);
    assert!(s.info().capped);
}

fn flt(column: &str, op: Op, value: Option<&str>) -> Filter {
    Filter {
        column: column.to_string(),
        op,
        value: value.map(str::to_string),
        value2: None,
        ignore_case: false,
    }
}

fn page_ids(s: &Session) -> Vec<i64> {
    ids(&s.try_page(0, 1000, PAGE_BUDGET_BYTES).unwrap())
}

#[test]
fn filter_pages_the_matching_rows_in_file_order() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &cancel).unwrap();
    // ids 5 3 9 1 7 2 8 0 6 4: those above 4 are 5 9 7 8 6.
    let n = s.filter(&[flt("id", Op::Gt, Some("4"))], &cancel).unwrap();
    assert_eq!(n, 5);
    assert_eq!(page_ids(&s), vec![5, 9, 7, 8, 6]);
    let i = s.info();
    assert_eq!((i.loaded, i.matched), (10, 5));
    assert_eq!(s.view_len(), 5);
    // Offsets and the clamp use the view length.
    assert_eq!(
        ids(&s.try_page(3, 100, PAGE_BUDGET_BYTES).unwrap()),
        vec![8, 6]
    );
    assert_eq!(s.try_page(5, 10, PAGE_BUDGET_BYTES).unwrap().num_rows(), 0);
    assert_eq!(s.try_page(7, 10, PAGE_BUDGET_BYTES).unwrap().num_rows(), 0);
    // Clearing restores the full view.
    assert_eq!(s.filter(&[], &cancel).unwrap(), 10);
    assert_eq!(s.info().matched, 10);
    assert_eq!(page_ids(&s), vec![5, 3, 9, 1, 7, 2, 8, 0, 6, 4]);
}

#[test]
fn matched_equals_loaded_with_no_filter() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let s = Session::open(&p, 4, &cancel).unwrap();
    assert_eq!(s.info().matched, 4);
}

#[test]
fn filter_with_sort_in_both_directions() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &cancel).unwrap();
    s.sort(Some(("id", Dir::Asc))).unwrap();
    s.filter(&[flt("id", Op::Gt, Some("4"))], &cancel).unwrap();
    assert_eq!(page_ids(&s), vec![5, 6, 7, 8, 9]);
    s.sort(Some(("id", Dir::Desc))).unwrap();
    assert_eq!(page_ids(&s), vec![9, 8, 7, 6, 5]);
    // Dropping the sort keeps the filter.
    s.sort(None).unwrap();
    assert_eq!(page_ids(&s), vec![5, 9, 7, 8, 6]);
    assert_eq!(s.info().matched, 5);
}

/// `key` has nulls and ties; `row` is the file position.
fn write_nulls(dir: &Path) -> PathBuf {
    let path = dir.join("nulls.parquet");
    let key = Int64Array::from(vec![
        Some(2),
        None,
        Some(1),
        Some(2),
        None,
        Some(1),
        Some(3),
    ]);
    let row = Int64Array::from(vec![0, 1, 2, 3, 4, 5, 6]);
    let schema = Arc::new(Schema::new(vec![
        Field::new("key", arrow::datatypes::DataType::Int64, true),
        Field::new("row", arrow::datatypes::DataType::Int64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(key) as ArrayRef, Arc::new(row) as ArrayRef],
    )
    .unwrap();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, None).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    path
}

fn rows_of(s: &Session) -> Vec<i64> {
    let b = s.view_window(0, 1000).unwrap();
    let col = b.column(1).as_any().downcast_ref::<Int64Array>().unwrap();
    (0..col.len()).map(|i| col.value(i)).collect()
}

#[test]
fn filtered_sort_puts_nulls_last_with_stable_ties() {
    let d = tempfile::tempdir().unwrap();
    let p = write_nulls(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &cancel).unwrap();
    // Drops row 6 (key 3); rows 1 and 4 are null and stay.
    s.filter(&[flt("row", Op::Lt, Some("6"))], &cancel).unwrap();
    s.sort(Some(("key", Dir::Asc))).unwrap();
    assert_eq!(rows_of(&s), vec![2, 5, 0, 3, 1, 4]);
    s.sort(Some(("key", Dir::Desc))).unwrap();
    assert_eq!(rows_of(&s), vec![0, 3, 2, 5, 1, 4]);
}

#[test]
fn filter_change_does_not_resort_and_sort_change_does_not_reevaluate() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let cancel = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &cancel).unwrap();
    assert_eq!(s.mask_evaluations(), 0);
    s.filter(&[flt("id", Op::Gt, Some("4"))], &cancel).unwrap();
    assert_eq!(s.mask_evaluations(), 1);
    s.sort(Some(("id", Dir::Asc))).unwrap();
    s.sort(Some(("id", Dir::Desc))).unwrap();
    s.sort(None).unwrap();
    assert_eq!(s.mask_evaluations(), 1, "sorting reuses the mask");
    assert_eq!(
        s.sort_computations(),
        2,
        "sort(None) computes no permutation"
    );
    // A failing sort changes nothing either.
    assert!(s.sort(Some(("nope", Dir::Asc))).is_err());
    assert_eq!(s.mask_evaluations(), 1);
    s.sort(Some(("id", Dir::Asc))).unwrap();
    assert_eq!(
        s.sort_computations(),
        4,
        "counts attempts, failed one included"
    );
    // A new filter is applied over the existing permutation: still ascending.
    s.filter(&[flt("id", Op::Lt, Some("3"))], &cancel).unwrap();
    assert_eq!(s.mask_evaluations(), 2);
    assert_eq!(s.sort_computations(), 4, "a filter change does not re-sort");
    assert_eq!(page_ids(&s), vec![0, 1, 2]);
    // Clearing evaluates nothing and does not re-sort.
    s.filter(&[], &cancel).unwrap();
    assert_eq!(s.mask_evaluations(), 2);
    assert_eq!(s.sort_computations(), 4);
    assert_eq!(page_ids(&s), (0..10).collect::<Vec<_>>());
}

#[test]
fn failed_or_cancelled_filter_keeps_the_previous_view() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &ok).unwrap();
    s.sort(Some(("id", Dir::Asc))).unwrap();
    s.filter(&[flt("id", Op::Gt, Some("6"))], &ok).unwrap();
    let before = page_ids(&s);
    assert_eq!(before, vec![7, 8, 9]);
    assert!(matches!(
        s.filter(&[flt("nope", Op::Equals, Some("1"))], &ok),
        Err(ViewerError::Io(_))
    ));
    assert!(matches!(
        s.filter(&[flt("id", Op::Gt, Some("abc"))], &ok),
        Err(ViewerError::Io(_))
    ));
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        s.filter(&[flt("id", Op::Lt, Some("2"))], &cancelled),
        Err(ViewerError::Cancelled)
    );
    assert_eq!(s.filter(&[], &cancelled), Err(ViewerError::Cancelled));
    assert_eq!(page_ids(&s), before);
    assert_eq!(s.info().matched, 3);
    // The old filter still applies after more rows... and the old sort too.
    s.sort(Some(("id", Dir::Desc))).unwrap();
    assert_eq!(page_ids(&s), vec![9, 8, 7]);
}

#[test]
fn load_all_extends_the_loaded_rows_and_keeps_filter_and_sort() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    s.sort(Some(("id", Dir::Desc))).unwrap();
    // Loaded 5 3 9: only 5 and 9 are above 4.
    assert_eq!(s.filter(&[flt("id", Op::Gt, Some("4"))], &ok).unwrap(), 2);
    assert_eq!(page_ids(&s), vec![9, 5]);
    s.load_all(100, &ok).unwrap();
    let i = s.info();
    assert_eq!((i.loaded, i.matched, i.capped), (10, 5, false));
    assert_eq!(page_ids(&s), vec![9, 8, 7, 6, 5]);
}

#[test]
fn cancelled_load_all_keeps_mask_and_view() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    s.filter(&[flt("id", Op::Gt, Some("4"))], &ok).unwrap();
    let cancelled = AtomicBool::new(true);
    assert_eq!(s.load_all(10, &cancelled), Err(ViewerError::Cancelled));
    let i = s.info();
    assert_eq!((i.loaded, i.matched), (3, 2));
    assert_eq!(page_ids(&s), vec![5, 9]);
}

#[test]
fn view_window_is_the_typed_view_clamped() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 100, &ok).unwrap();
    let w = s.view_window(2, 3).unwrap();
    assert_eq!(ids(&w), vec![9, 1, 7]);
    assert_eq!(s.view_len(), 10);
    s.filter(&[flt("id", Op::Gt, Some("4"))], &ok).unwrap();
    s.sort(Some(("id", Dir::Desc))).unwrap();
    assert_eq!(s.view_len(), 5);
    let all = s.view_window(0, 100).unwrap();
    assert_eq!(ids(&all), vec![9, 8, 7, 6, 5]);
    // The window equals the matching rows of the page in view order.
    assert_eq!(ids(&s.view_window(1, 3).unwrap()), vec![8, 7, 6]);
    // Clamped at the end, empty past it, still typed with the schema.
    assert_eq!(ids(&s.view_window(3, 100).unwrap()), vec![6, 5]);
    for off in [5, 6, 1000, usize::MAX] {
        let e = s.view_window(off, 10).unwrap();
        assert_eq!((e.num_rows(), e.num_columns()), (0, 2));
    }
    assert_eq!(s.view_window(0, usize::MAX).unwrap().num_rows(), 5);
    assert_eq!(s.view_window(2, 0).unwrap().num_rows(), 0);
    // Typed: the id column is still Int64.
    assert_eq!(
        all.column(0).data_type(),
        &arrow::datatypes::DataType::Int64
    );
}

#[test]
fn view_window_keeps_long_cells_that_try_page_cuts() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("long.parquet");
    let long = "x".repeat(12_000);
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", arrow::datatypes::DataType::Int64, false),
        Field::new("t", arrow::datatypes::DataType::Utf8, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
            Arc::new(StringArray::from(vec!["short".to_string(), long.clone()])),
        ],
    )
    .unwrap();
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), schema, None).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&path, 100, &ok).unwrap();
    s.filter(&[flt("id", Op::Equals, Some("2"))], &ok).unwrap();
    let w = s.view_window(0, 10).unwrap();
    let t = w.column(1).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(t.value(0), long);
    let page = s.try_page(0, 10, PAGE_BUDGET_BYTES).unwrap();
    let t = page
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(t.value(0).chars().count(), 10_001);
    assert!(t.value(0).ends_with('…'));
}

#[test]
fn cancel_during_the_load_all_mask_rebuild_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    s.sort(Some(("id", Dir::Desc))).unwrap();
    s.filter(&[flt("id", Op::Gt, Some("4"))], &ok).unwrap();
    let info = s.info();
    let page = page_ids(&s);
    let window = ids(&s.view_window(0, 100).unwrap());
    assert_eq!(page, vec![9, 5]);
    // The flag flips after the rows are read, at the first poll of the mask.
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    s.set_mask_hook(Some(Box::new(move |_| f.store(true, Ordering::Relaxed))));
    assert_eq!(s.load_all(100, &flag), Err(ViewerError::Cancelled));
    s.set_mask_hook(None);
    assert_eq!(s.info(), info);
    assert_eq!(s.view_len(), 2);
    assert_eq!(page_ids(&s), page);
    assert_eq!(ids(&s.view_window(0, 100).unwrap()), window);
    // Sort and filter state are intact: the old filter still applies on re-sort.
    s.sort(Some(("id", Dir::Asc))).unwrap();
    assert_eq!(page_ids(&s), vec![5, 9]);
    // And a later load_all works.
    s.load_all(100, &ok).unwrap();
    assert_eq!((s.info().loaded, s.info().matched), (10, 5));
    assert_eq!(page_ids(&s), vec![5, 6, 7, 8, 9]);
}

#[test]
fn load_all_limited_with_filter_and_sort() {
    let d = tempfile::tempdir().unwrap();
    let p = write_ten(d.path());
    let ok = AtomicBool::new(false);
    let mut s = Session::open(&p, 3, &ok).unwrap();
    s.sort(Some(("id", Dir::Asc))).unwrap();
    s.filter(&[flt("id", Op::Gt, Some("4"))], &ok).unwrap();
    let held = s.info().loaded;
    assert_eq!(held, 3);
    // A byte budget below what is held loads nothing.
    s.load_all_limited(100, 1, &ok).unwrap();
    assert_eq!(s.info().loaded, 3);
    assert_eq!(page_ids(&s), vec![5, 9]);
    // A row budget of 6 loads 5 3 9 1 7 2.
    s.load_all_limited(6, usize::MAX, &ok).unwrap();
    let i = s.info();
    assert_eq!((i.loaded, i.capped, i.matched), (6, true, 3));
    assert_eq!(page_ids(&s), vec![5, 7, 9]);
    s.load_all_limited(100, usize::MAX, &ok).unwrap();
    let i = s.info();
    assert_eq!((i.loaded, i.capped, i.matched), (10, false, 5));
    assert_eq!(page_ids(&s), vec![5, 6, 7, 8, 9]);
}

#[test]
fn filter_then_sort_equals_sort_then_filter() {
    let d = tempfile::tempdir().unwrap();
    let p = write_nulls(d.path());
    let ok = AtomicBool::new(false);
    let f = [flt("row", Op::NotEquals, Some("3"))];
    for sort in [None, Some(Dir::Asc), Some(Dir::Desc)] {
        let col = sort.map(|d| ("key", d));
        let mut a = Session::open(&p, 100, &ok).unwrap();
        a.filter(&f, &ok).unwrap();
        a.sort(col).unwrap();
        let mut b = Session::open(&p, 100, &ok).unwrap();
        b.sort(col).unwrap();
        b.filter(&f, &ok).unwrap();
        assert_eq!(rows_of(&a), rows_of(&b), "{sort:?}");
        assert_eq!(rows_of(&a).len(), 6);
        assert_eq!(a.info(), b.info());
    }
}
