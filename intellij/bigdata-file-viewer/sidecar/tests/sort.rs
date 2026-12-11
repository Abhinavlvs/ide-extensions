use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, ListArray, RecordBatch, StringArray,
    TimestampMicrosecondArray, UInt32Array,
};
use arrow::datatypes::{Field, Int32Type, Schema};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::sort::{sorted_indices, Dir};

fn one(name: &str, a: ArrayRef) -> RecordBatch {
    let schema = Schema::new(vec![Field::new(name, a.data_type().clone(), true)]);
    RecordBatch::try_new(Arc::new(schema), vec![a]).unwrap()
}

fn idx(a: &UInt32Array) -> Vec<u32> {
    a.values().to_vec()
}

#[test]
fn sort_ints_asc_desc_nulls_last() {
    let b = one(
        "x",
        Arc::new(Int64Array::from(vec![
            Some(3),
            None,
            Some(1),
            Some(2),
            None,
        ])),
    );
    assert_eq!(
        idx(&sorted_indices(&b, "x", Dir::Asc).unwrap()),
        vec![2, 3, 0, 1, 4]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "x", Dir::Desc).unwrap()),
        vec![0, 3, 2, 1, 4]
    );
}

#[test]
fn sort_is_stable_for_ties() {
    let b = one("x", Arc::new(Int64Array::from(vec![1, 0, 1, 0, 1])));
    assert_eq!(
        idx(&sorted_indices(&b, "x", Dir::Asc).unwrap()),
        vec![1, 3, 0, 2, 4]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "x", Dir::Desc).unwrap()),
        vec![0, 2, 4, 1, 3]
    );
}

#[test]
fn sort_strings() {
    let b = one(
        "s",
        Arc::new(StringArray::from(vec![
            Some("pear"),
            None,
            Some("apple"),
            Some("fig"),
        ])),
    );
    assert_eq!(
        idx(&sorted_indices(&b, "s", Dir::Asc).unwrap()),
        vec![2, 3, 0, 1]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "s", Dir::Desc).unwrap()),
        vec![0, 3, 2, 1]
    );
}

#[test]
fn sort_bool() {
    let b = one(
        "b",
        Arc::new(BooleanArray::from(vec![
            Some(true),
            None,
            Some(false),
            Some(true),
        ])),
    );
    assert_eq!(
        idx(&sorted_indices(&b, "b", Dir::Asc).unwrap()),
        vec![2, 0, 3, 1]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "b", Dir::Desc).unwrap()),
        vec![0, 3, 2, 1]
    );
}

#[test]
fn sort_timestamps() {
    let ts = TimestampMicrosecondArray::from(vec![Some(300), Some(-5), None, Some(100)])
        .with_timezone("+00:00");
    let b = one("t", Arc::new(ts));
    assert_eq!(
        idx(&sorted_indices(&b, "t", Dir::Asc).unwrap()),
        vec![1, 3, 0, 2]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "t", Dir::Desc).unwrap()),
        vec![0, 3, 1, 2]
    );
}

#[test]
fn sort_floats_nan_inf_null_total_order() {
    let b = one(
        "f",
        Arc::new(Float64Array::from(vec![
            Some(f64::NAN),
            Some(1.5),
            None,
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
            Some(-2.0),
        ])),
    );
    // asc: -inf, -2.0, 1.5, +inf, NaN, null
    assert_eq!(
        idx(&sorted_indices(&b, "f", Dir::Asc).unwrap()),
        vec![4, 5, 1, 3, 0, 2]
    );
    // desc: NaN, +inf, 1.5, -2.0, -inf, null
    assert_eq!(
        idx(&sorted_indices(&b, "f", Dir::Desc).unwrap()),
        vec![0, 3, 1, 5, 4, 2]
    );
}

#[test]
fn sort_nested_column_by_rendered_text() {
    let list = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
        Some(vec![Some(2), Some(1)]),
        None,
        Some(vec![Some(1), Some(9)]),
        Some(vec![Some(1)]),
    ]);
    let b = one("l", Arc::new(list));
    // rendered: "[2,1]", null, "[1,9]", "[1]"; text order: "[1,9]" < "[1]" < "[2,1]"
    assert_eq!(
        idx(&sorted_indices(&b, "l", Dir::Asc).unwrap()),
        vec![2, 3, 0, 1]
    );
    assert_eq!(
        idx(&sorted_indices(&b, "l", Dir::Desc).unwrap()),
        vec![0, 3, 2, 1]
    );
}

#[test]
fn sort_unknown_column_is_an_error() {
    let b = one("x", Arc::new(Int64Array::from(vec![1])));
    assert!(matches!(
        sorted_indices(&b, "nope", Dir::Asc),
        Err(ViewerError::Io(_))
    ));
}

#[test]
fn sort_empty_batch() {
    let b = one("x", Arc::new(Int64Array::from(Vec::<i64>::new())));
    assert_eq!(sorted_indices(&b, "x", Dir::Asc).unwrap().len(), 0);
}
