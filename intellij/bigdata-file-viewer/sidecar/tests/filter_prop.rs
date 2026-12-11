//! Property tests: `evaluate` against a plain reference model.
//! `PROPTEST_CASES` raises the case count (default 128 here).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use arrow::array::{
    ArrayRef, Date32Array, Decimal128Array, Float32Array, Float64Array, Int64Array, RecordBatch,
    StringArray, TimestampMillisecondArray,
};
use bdfv_sidecar::filter::{evaluate, Filter, Op};
use proptest::prelude::*;

fn run(b: &RecordBatch, filters: &[Filter]) -> Vec<bool> {
    let m = evaluate(b, filters, &AtomicBool::new(false)).unwrap();
    (0..m.len()).map(|i| m.value(i)).collect()
}

fn filter(column: &str, op: Op, v: &str, v2: &str, ic: bool) -> Filter {
    Filter {
        column: column.to_string(),
        op,
        value: Some(v.to_string()),
        value2: Some(v2.to_string()),
        ignore_case: ic,
    }
}

fn ordered_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Equals),
        Just(Op::NotEquals),
        Just(Op::Lt),
        Just(Op::Le),
        Just(Op::Gt),
        Just(Op::Ge),
        Just(Op::Between),
    ]
}

fn text_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Contains),
        Just(Op::NotContains),
        Just(Op::Equals),
        Just(Op::NotEquals),
        Just(Op::StartsWith),
        Just(Op::EndsWith),
    ]
}

/// Reference for an ordered operator on a value, `None` when the cell is null
/// or unordered (NaN).
fn ref_ord<T: PartialOrd + Copy>(op: Op, cell: Option<T>, a: T, b: T) -> bool {
    let Some(v) = cell else { return false };
    match op {
        Op::Equals => v == a,
        Op::NotEquals => v.partial_cmp(&a).is_some_and(std::cmp::Ordering::is_ne),
        Op::Lt => v < a,
        Op::Le => v <= a,
        Op::Gt => v > a,
        Op::Ge => v >= a,
        Op::Between => v >= a && v <= b,
        _ => unreachable!(),
    }
}

/// Reference for the text operators. Case-insensitive matching here compares
/// ASCII letters one char at a time (the generated text is ASCII, where simple
/// lower-casing and this agree by definition), instead of calling the lower
/// casing the engine uses.
fn ref_text(op: Op, cell: &Option<String>, needle: &str, ic: bool) -> bool {
    let Some(c) = cell else { return false };
    let c: Vec<char> = c.chars().collect();
    let n: Vec<char> = needle.chars().collect();
    let same = |x: &char, y: &char| {
        if ic {
            x.eq_ignore_ascii_case(y)
        } else {
            x == y
        }
    };
    let eq_at = |at: usize| {
        n.len() + at <= c.len() && c[at..at + n.len()].iter().zip(&n).all(|(x, y)| same(x, y))
    };
    let has = (0..=c.len()).any(eq_at);
    match op {
        Op::Contains => has,
        Op::NotContains => !has,
        Op::Equals => c.len() == n.len() && eq_at(0),
        Op::NotEquals => !(c.len() == n.len() && eq_at(0)),
        Op::StartsWith => eq_at(0),
        Op::EndsWith => c.len() >= n.len() && eq_at(c.len() - n.len()),
        _ => unreachable!(),
    }
}

fn ints() -> impl Strategy<Value = Vec<Option<i64>>> {
    let v = prop_oneof![
        4 => (-5i64..5).prop_map(Some),
        1 => Just(None),
        1 => Just(Some(i64::MAX)),
        1 => Just(Some(i64::MIN)),
        1 => Just(Some((1i64 << 53) + 1)),
    ];
    proptest::collection::vec(v, 0..200)
}

fn floats() -> impl Strategy<Value = Vec<Option<f64>>> {
    let v = prop_oneof![
        4 => (-4i32..4).prop_map(|i| Some(f64::from(i) / 2.0)),
        1 => Just(None),
        1 => Just(Some(f64::NAN)),
        1 => Just(Some(f64::INFINITY)),
        1 => Just(Some(f64::NEG_INFINITY)),
    ];
    proptest::collection::vec(v, 0..200)
}

fn strings() -> impl Strategy<Value = Vec<Option<String>>> {
    let v = prop_oneof![
        4 => "[aAbB]{0,4}".prop_map(Some),
        1 => Just(None),
    ];
    proptest::collection::vec(v, 0..200)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(128)
    ))]

    #[test]
    fn int64_matches_reference(
        data in ints(), op in ordered_op(),
        a in prop_oneof![(-5i64..5), Just(i64::MAX), Just((1i64 << 53) + 1)],
        b in -5i64..5,
    ) {
        let col: ArrayRef = Arc::new(Int64Array::from(data.clone()));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let got = run(&batch, &[filter("c", op, &a.to_string(), &b.to_string(), false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn double_matches_reference(
        data in floats(), op in ordered_op(),
        a in prop_oneof![(-4i32..4).prop_map(|i| f64::from(i) / 2.0), Just(f64::NAN), Just(f64::INFINITY)],
        b in (-4i32..4).prop_map(|i| f64::from(i) / 2.0),
    ) {
        let col: ArrayRef = Arc::new(Float64Array::from(data.clone()));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let (sa, sb) = (format!("{a}"), format!("{b}"));
        let got = run(&batch, &[filter("c", op, &sa, &sb, false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn string_matches_reference(
        data in strings(), op in text_op(), needle in "[aAb]{0,2}", ic in any::<bool>(),
    ) {
        let col: ArrayRef = Arc::new(StringArray::from(data.clone()));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let got = run(&batch, &[filter("c", op, &needle, "", ic)]);
        let want: Vec<bool> = data.iter().map(|v| ref_text(op, v, &needle, ic)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn combined_filters_are_the_and_of_each(
        rows in proptest::collection::vec(
            (proptest::option::of(-3i64..3), proptest::option::of("[ab]{0,3}")), 0..150),
        iop in ordered_op(), top in text_op(),
        a in -3i64..3, b in -3i64..3, needle in "[ab]{0,2}", ic in any::<bool>(),
    ) {
        let n: Vec<Option<i64>> = rows.iter().map(|r| r.0).collect();
        let s: Vec<Option<String>> = rows.iter().map(|r| r.1.clone()).collect();
        let batch = RecordBatch::try_from_iter([
            ("n", Arc::new(Int64Array::from(n.clone())) as ArrayRef),
            ("s", Arc::new(StringArray::from(s.clone())) as ArrayRef),
        ]).unwrap();
        let f1 = filter("n", iop, &a.to_string(), &b.to_string(), false);
        let f2 = filter("s", top, &needle, "", ic);
        let both = run(&batch, &[f1.clone(), f2.clone()]);
        let want: Vec<bool> = n.iter().zip(&s)
            .map(|(x, y)| ref_ord(iop, *x, a, b) && ref_text(top, y, &needle, ic))
            .collect();
        prop_assert_eq!(&both, &want);
        // And the order of the filters does not matter.
        prop_assert_eq!(run(&batch, &[f2, f1]), want);
    }

    #[test]
    fn float_with_negative_zero_matches_reference(
        data in proptest::collection::vec(
            prop_oneof![
                4 => (-2i32..3).prop_map(|i| Some(f64::from(i) / 2.0)),
                1 => Just(Some(-0.0)),
                1 => Just(Some(f64::NAN)),
                1 => Just(None),
            ], 0..100),
        op in ordered_op(),
        a in prop_oneof![Just(0.0f64), Just(-0.0), Just(0.5), Just(-1.0)],
        b in prop_oneof![Just(0.0f64), Just(-0.0), Just(1.0)],
    ) {
        let col: ArrayRef = Arc::new(Float64Array::from(data.clone()));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let got = run(&batch, &[filter("c", op, &format!("{a:?}"), &format!("{b:?}"), false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn float32_matches_reference(
        data in proptest::collection::vec(
            prop_oneof![
                4 => (-4i32..4).prop_map(|i| Some(i as f32 / 4.0)),
                1 => Just(Some(f32::NAN)),
                1 => Just(Some(f32::INFINITY)),
                1 => Just(Some(-0.0f32)),
                1 => Just(None),
            ], 0..100),
        op in ordered_op(),
        a in (-4i32..4).prop_map(|i| i as f32 / 4.0),
        b in (-4i32..4).prop_map(|i| i as f32 / 4.0),
    ) {
        let col: ArrayRef = Arc::new(Float32Array::from(data.clone()));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let got = run(&batch, &[filter("c", op, &format!("{a:?}"), &format!("{b:?}"), false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }

    /// Decimal(10,2) cells in cents against values with three decimals.
    #[test]
    fn decimal_matches_reference(
        data in proptest::collection::vec(proptest::option::of(-300i128..300), 0..100),
        op in ordered_op(),
        a in -3000i64..3000, b in -3000i64..3000,
    ) {
        let col: ArrayRef = Arc::new(
            Decimal128Array::from(data.clone()).with_precision_and_scale(10, 2).unwrap(),
        );
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let milli = |v: i64| format!("{}{}.{:03}", if v < 0 { "-" } else { "" }, v.abs() / 1000, v.abs() % 1000);
        let got = run(&batch, &[filter("c", op, &milli(a), &milli(b), false)]);
        // Cells in thousandths, so the comparison is exact integer arithmetic.
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, v.map(|c| c as i64 * 10), a, b)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn date_matches_reference(
        data in proptest::collection::vec(proptest::option::of(0i32..8), 0..100),
        op in ordered_op(), a in 0i32..8, b in 0i32..8,
    ) {
        // Day k is 2024-01-(1 + k), which is 19723 + k days from the epoch.
        let col: ArrayRef = Arc::new(Date32Array::from(
            data.iter().map(|v| v.map(|k| 19723 + k)).collect::<Vec<_>>(),
        ));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        let day = |k: i32| format!("2024-01-{:02}", 1 + k);
        let got = run(&batch, &[filter("c", op, &day(a), &day(b), false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn timestamp_matches_reference(
        data in proptest::collection::vec(proptest::option::of(0i64..8), 0..100),
        op in ordered_op(), a in 0i64..8, b in 0i64..8, offset in prop_oneof![Just(0i64), Just(2), Just(5)],
    ) {
        // Step k is k * 500 ms after 2024-01-01T00:00:00Z.
        let base = 1_704_067_200_000i64;
        let col: ArrayRef = Arc::new(TimestampMillisecondArray::from(
            data.iter().map(|v| v.map(|k| base + k * 500)).collect::<Vec<_>>(),
        ));
        let batch = RecordBatch::try_from_iter([("c", col)]).unwrap();
        // Local time is `offset` hours ahead of UTC and stays on 2024-01-01.
        let text = |k: i64| {
            let ms = (k * 500 + offset * 3_600_000).rem_euclid(86_400_000);
            let day = 1 + (k * 500 + offset * 3_600_000).div_euclid(86_400_000);
            format!(
                "2024-01-{day:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:00",
                ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000,
                if offset < 0 { "-" } else { "+" }, offset.abs()
            )
        };
        let got = run(&batch, &[filter("c", op, &text(a), &text(b), false)]);
        let want: Vec<bool> = data.iter().map(|v| ref_ord(op, *v, a, b)).collect();
        prop_assert_eq!(got, want);
    }
}

/// Batches around the chunk size, and no rows at all, with a filter on each
/// kind of column.
#[test]
fn chunk_boundaries_and_empty_batches() {
    for rows in [0usize, 1, 65_535, 65_536, 65_537, 131_072, 131_073] {
        let n: Vec<Option<i64>> = (0..rows)
            .map(|i| (i % 5 != 0).then_some((i % 7) as i64))
            .collect();
        let s: Vec<Option<String>> = (0..rows)
            .map(|i| (i % 3 != 0).then(|| format!("v{}", i % 4)))
            .collect();
        let f: Vec<Option<f64>> = (0..rows)
            .map(|i| {
                if i % 9 == 0 {
                    Some(f64::NAN)
                } else {
                    Some((i % 4) as f64)
                }
            })
            .collect();
        let batch = RecordBatch::try_from_iter([
            ("n", Arc::new(Int64Array::from(n.clone())) as ArrayRef),
            ("s", Arc::new(StringArray::from(s.clone())) as ArrayRef),
            ("f", Arc::new(Float64Array::from(f.clone())) as ArrayRef),
        ])
        .unwrap();
        let got = run(
            &batch,
            &[
                filter("n", Op::Ge, "3", "", false),
                filter("s", Op::Contains, "V1", "", true),
                filter("f", Op::Lt, "3", "", false),
            ],
        );
        assert_eq!(got.len(), rows);
        let want: Vec<bool> = (0..rows)
            .map(|i| {
                ref_ord(Op::Ge, n[i], 3, 0)
                    && ref_text(Op::Contains, &s[i], "V1", true)
                    && ref_ord(Op::Lt, f[i], 3.0, 0.0)
            })
            .collect();
        assert_eq!(got, want, "{rows} rows");
        // No filters, and an unconditional one, on the same sizes.
        assert_eq!(run(&batch, &[]), vec![true; rows]);
        let nulls = run(&batch, &[filter("n", Op::IsNull, "", "", false)]);
        assert_eq!(nulls, n.iter().map(Option::is_none).collect::<Vec<_>>());
    }
}
