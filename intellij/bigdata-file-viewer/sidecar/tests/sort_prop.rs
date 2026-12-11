//! Property tests: `sorted_indices` against a simple reference model.
//! `PROPTEST_CASES` raises the case count (default 128 here).

use std::cmp::Ordering;
use std::sync::Arc;

use arrow::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray, UInt32Array,
};
use arrow::datatypes::{Field, Schema};
use bdfv_sidecar::sort::{sorted_indices, Dir};
use proptest::prelude::*;

fn batch(col: ArrayRef) -> RecordBatch {
    let schema = Schema::new(vec![Field::new("c", col.data_type().clone(), true)]);
    RecordBatch::try_new(Arc::new(schema), vec![col]).unwrap()
}

/// Reference: stable sort of row numbers; nulls last in both directions,
/// non-null keys by `cmp`, reversed for descending.
fn reference<T>(keys: &[Option<T>], dir: Dir, cmp: impl Fn(&T, &T) -> Ordering) -> Vec<u32> {
    let mut idx: Vec<u32> = (0..keys.len() as u32).collect();
    idx.sort_by(|&a, &b| match (&keys[a as usize], &keys[b as usize]) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => match dir {
            Dir::Asc => cmp(x, y),
            Dir::Desc => cmp(y, x),
        },
    });
    idx
}

fn got(col: ArrayRef, dir: Dir) -> Vec<u32> {
    let out: UInt32Array = sorted_indices(&batch(col), "c", dir).unwrap();
    out.values().to_vec()
}

fn dir() -> impl Strategy<Value = Dir> {
    prop_oneof![Just(Dir::Asc), Just(Dir::Desc)]
}

fn float() -> impl Strategy<Value = f64> {
    prop_oneof![
        3 => (-4i32..4).prop_map(f64::from),
        1 => Just(f64::NAN),
        1 => Just(f64::INFINITY),
        1 => Just(f64::NEG_INFINITY),
        1 => Just(0.0),
        1 => Just(-0.0),
    ]
}

fn opt<T: std::fmt::Debug + Clone + 'static>(
    s: impl Strategy<Value = T> + 'static,
) -> impl Strategy<Value = Option<T>> {
    prop_oneof![1 => Just(None), 3 => s.prop_map(Some)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn ints_match_the_reference(keys in prop::collection::vec(opt(-5i64..5), 0..200), d in dir()) {
        let col: ArrayRef = Arc::new(Int64Array::from(keys.clone()));
        prop_assert_eq!(got(col, d), reference(&keys, d, |a, b| a.cmp(b)));
    }

    #[test]
    fn floats_match_the_total_order_reference(keys in prop::collection::vec(opt(float()), 0..200), d in dir()) {
        let col: ArrayRef = Arc::new(Float64Array::from(keys.clone()));
        prop_assert_eq!(got(col, d), reference(&keys, d, |a, b| a.total_cmp(b)));
    }

    #[test]
    fn strings_match_the_reference(
        keys in prop::collection::vec(opt(prop::sample::select(vec!["", "a", "b", "é", "日本", "😀", "zz"])), 0..200),
        d in dir(),
    ) {
        let col: ArrayRef = Arc::new(StringArray::from(keys.clone()));
        prop_assert_eq!(got(col, d), reference(&keys, d, |a, b| a.as_bytes().cmp(b.as_bytes())));
    }

    #[test]
    fn bools_match_the_reference(keys in prop::collection::vec(opt(any::<bool>()), 0..200), d in dir()) {
        let col: ArrayRef = Arc::new(BooleanArray::from(keys.clone()));
        prop_assert_eq!(got(col, d), reference(&keys, d, |a, b| a.cmp(b)));
    }

    /// The result is always a permutation of the row numbers.
    #[test]
    fn result_is_a_permutation(keys in prop::collection::vec(opt(float()), 0..300), d in dir()) {
        let mut idx = got(Arc::new(Float64Array::from(keys.clone())), d);
        idx.sort_unstable();
        prop_assert_eq!(idx, (0..keys.len() as u32).collect::<Vec<_>>());
    }
}
