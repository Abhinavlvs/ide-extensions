//! Filter engine over the committed fixtures and hand-built batches.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::Int32Builder;
use arrow::array::{
    Array, ArrayRef, BooleanArray, Decimal128Array, Float64Array, Int64Array, ListBuilder,
    RecordBatch, StringArray, UInt64Array,
};
use arrow::datatypes::Field;
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::filter::{evaluate, evaluate_with_hook, Filter, Op, CHUNK_ROWS};
use bdfv_sidecar::reader::open_reader;
use bdfv_sidecar::testsupport::fixture;

fn load(name: &str) -> RecordBatch {
    let mut r = open_reader(&fixture(name)).unwrap();
    r.read_range(0, 1000, &AtomicBool::new(false)).unwrap()
}

fn flt(column: &str, op: Op, value: Option<&str>, value2: Option<&str>, ic: bool) -> Filter {
    Filter {
        column: column.to_string(),
        op,
        value: value.map(str::to_string),
        value2: value2.map(str::to_string),
        ignore_case: ic,
    }
}

fn run(b: &RecordBatch, filters: &[Filter]) -> Result<Vec<usize>, ViewerError> {
    let m = evaluate(b, filters, &AtomicBool::new(false))?;
    assert_eq!(m.len(), b.num_rows());
    assert_eq!(m.null_count(), 0);
    Ok((0..m.len()).filter(|&i| m.value(i)).collect())
}

struct Case(
    &'static str,
    Op,
    Option<&'static str>,
    Option<&'static str>,
    bool,
    &'static [usize],
);

fn check(file: &str, b: &RecordBatch, cases: &[Case]) {
    for Case(col, op, v, v2, ic, want) in cases {
        let got = run(b, &[flt(col, *op, *v, *v2, *ic)])
            .unwrap_or_else(|e| panic!("{file} {col} {op:?} {v:?}: {e}"));
        assert_eq!(&got, want, "{file}: {col} {op:?} {v:?} {v2:?} ic={ic}");
    }
}

use Op::*;

/// Columns and values that types.parquet and types.avro share (6 rows).
const SHARED: &[Case] = &[
    // text
    Case("s", Contains, Some("ain"), None, false, &[1]),
    Case("s", Contains, Some("AIN"), None, false, &[]),
    Case("s", Contains, Some("AIN"), None, true, &[1]),
    Case("s", NotContains, Some("ain"), None, false, &[0, 2, 3, 4]),
    Case("s", Equals, Some(""), None, false, &[0]),
    Case("s", Equals, Some("PLAIN"), None, true, &[1]),
    Case("s", NotEquals, Some("plain"), None, false, &[0, 2, 3, 4]),
    Case("s", StartsWith, Some("pl"), None, false, &[1]),
    Case("s", StartsWith, Some("HÉ"), None, true, &[2]),
    Case("s", EndsWith, Some("ld"), None, false, &[2]),
    Case("s", Contains, Some("日本"), None, false, &[3]),
    Case("s", Contains, Some("😀"), None, false, &[4]),
    Case("s", Contains, Some(""), None, false, &[0, 1, 2, 3, 4]),
    Case("s", IsNull, None, None, false, &[5]),
    Case("s", NotNull, None, None, false, &[0, 1, 2, 3, 4]),
    // int32: [3, -1, null, 3, MAX, MIN]
    Case("i32", Equals, Some("3"), None, false, &[0, 3]),
    Case("i32", NotEquals, Some("3"), None, false, &[1, 4, 5]),
    Case("i32", Lt, Some("0"), None, false, &[1, 5]),
    Case("i32", Le, Some("3"), None, false, &[0, 1, 3, 5]),
    Case("i32", Gt, Some("3"), None, false, &[4]),
    Case("i32", Ge, Some("3"), None, false, &[0, 3, 4]),
    Case("i32", Between, Some("-1"), Some("3"), false, &[0, 1, 3]),
    Case("i32", Between, Some("3"), Some("-1"), false, &[]),
    Case("i32", Gt, Some("99999999999999999999"), None, false, &[]),
    Case("i32", IsNull, None, None, false, &[2]),
    Case("i32", NotNull, None, None, false, &[0, 1, 3, 4, 5]),
    // int64: [1e10, null, -5, 1e10, 0, 7]
    Case("i64", Equals, Some("10000000000"), None, false, &[0, 3]),
    Case(
        "i64",
        NotEquals,
        Some("10000000000"),
        None,
        false,
        &[2, 4, 5],
    ),
    Case("i64", Between, Some("-5"), Some("7"), false, &[2, 4, 5]),
    Case("i64", Lt, Some(" 1 "), None, false, &[2, 4]),
    // float and double: [1.5, NaN, inf, -inf, null, 1.5]
    Case("f64", Equals, Some("1.5"), None, false, &[0, 5]),
    Case("f64", NotEquals, Some("1.5"), None, false, &[2, 3]),
    Case("f64", Lt, Some("2"), None, false, &[0, 3, 5]),
    Case("f64", Gt, Some("1.5"), None, false, &[2]),
    Case("f64", Ge, Some("1.5"), None, false, &[0, 2, 5]),
    Case("f64", Le, Some("1.5"), None, false, &[0, 3, 5]),
    Case("f64", Between, Some("1"), Some("inf"), false, &[0, 2, 5]),
    Case("f64", Gt, Some("-inf"), None, false, &[0, 2, 5]),
    Case("f64", Equals, Some("inf"), None, false, &[2]),
    Case("f64", Equals, Some("NaN"), None, false, &[]),
    Case("f64", NotEquals, Some("NaN"), None, false, &[]),
    Case("f64", IsNull, None, None, false, &[4]),
    Case("f64", NotNull, None, None, false, &[0, 1, 2, 3, 5]),
    Case("f32", Equals, Some("1.5"), None, false, &[0, 5]),
    Case("f32", NotEquals, Some("1.5"), None, false, &[2, 3]),
    Case("f32", Lt, Some("0"), None, false, &[3]),
    // boolean: [T, F, null, T, F, T]
    Case("flag", IsTrue, None, None, false, &[0, 3, 5]),
    Case("flag", IsFalse, None, None, false, &[1, 4]),
    Case("flag", IsNull, None, None, false, &[2]),
    Case("flag", NotNull, None, None, false, &[0, 1, 3, 4, 5]),
    // decimal(10,2): [123.45, -2.50, null, 123.45, 0, 999999.99]
    Case("price", Equals, Some("123.45"), None, false, &[0, 3]),
    Case("price", Equals, Some("123.450"), None, false, &[0, 3]),
    Case("price", Equals, Some("123.4500001"), None, false, &[]),
    Case("price", NotEquals, Some("123.45"), None, false, &[1, 4, 5]),
    Case("price", Lt, Some("0"), None, false, &[1]),
    Case("price", Le, Some("-0.0"), None, false, &[1, 4]),
    Case("price", Gt, Some("123.449"), None, false, &[0, 3, 5]),
    Case("price", Gt, Some("123.4500001"), None, false, &[5]),
    Case("price", Lt, Some("123.4500001"), None, false, &[0, 1, 3, 4]),
    Case("price", Between, Some("-2.5"), Some("0"), false, &[1, 4]),
    Case("price", Equals, Some("+999999.99"), None, false, &[5]),
    Case(
        "price",
        Gt,
        Some("1000000000000000000000000000000000000000"),
        None,
        false,
        &[],
    ),
    Case(
        "price",
        Lt,
        Some("1000000000000000000000000000000000000000"),
        None,
        false,
        &[0, 1, 3, 4, 5],
    ),
    Case("price", IsNull, None, None, false, &[2]),
    // date: [2024-01-01, 1970-01-01, null, 1969-12-31, 2024-01-01, 2000-02-29]
    Case("day", Equals, Some("2024-01-01"), None, false, &[0, 4]),
    Case("day", Lt, Some("1970-01-01"), None, false, &[3]),
    Case("day", Ge, Some("2000-02-29"), None, false, &[0, 4, 5]),
    Case(
        "day",
        Between,
        Some("1970-01-01"),
        Some("2000-02-29"),
        false,
        &[1, 5],
    ),
    Case(
        "day",
        NotEquals,
        Some("2024-01-01"),
        None,
        false,
        &[1, 3, 5],
    ),
    Case("day", IsNull, None, None, false, &[2]),
    // timestamps (ms): [2024-01-01T00:00:00.123Z, epoch, null, epoch - 1s, same as 0, 2000-02-29]
    Case(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01T00:00:00.123Z"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01T00:00:00.123"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01 00:00:00.123"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01T02:00:00.123+02:00"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_utc",
        Equals,
        Some("2023-12-31T19:00:00.123-05:00"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_utc",
        Lt,
        Some("1970-01-01T00:00:00Z"),
        None,
        false,
        &[3],
    ),
    Case(
        "ts_ms_utc",
        Ge,
        Some("1970-01-01"),
        None,
        false,
        &[0, 1, 4, 5],
    ),
    Case(
        "ts_ms_utc",
        Between,
        Some("2000-02-29T00:00:00Z"),
        Some("2000-02-29T00:00:00.001Z"),
        false,
        &[5],
    ),
    Case(
        "ts_ms_utc",
        NotEquals,
        Some("1970-01-01T00:00:00Z"),
        None,
        false,
        &[0, 3, 4, 5],
    ),
    Case(
        "ts_ms_local",
        Equals,
        Some("2024-01-01T00:00:00.123"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_local",
        Equals,
        Some("2024-01-01T01:00:00.123+01:00"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_ms_local",
        Equals,
        Some("2024-01-01T01:00:00.123"),
        None,
        false,
        &[],
    ),
    Case("ts_ms_local", IsNull, None, None, false, &[2]),
    // microseconds: the fixture adds 7 microseconds, so milliseconds do not match exactly.
    Case(
        "ts_us_utc",
        Equals,
        Some("2024-01-01T00:00:00.123007Z"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_us_utc",
        Equals,
        Some("2024-01-01T00:00:00.123Z"),
        None,
        false,
        &[],
    ),
    Case(
        "ts_us_utc",
        Gt,
        Some("2024-01-01T00:00:00.123Z"),
        None,
        false,
        &[0, 4],
    ),
    Case(
        "ts_us_local",
        Lt,
        Some("2024-01-01T00:00:00.123008"),
        None,
        false,
        &[0, 1, 3, 4, 5],
    ),
    // bytes shown as hex: [dead, empty, null, 00, dead, ffffff]
    Case("payload", StartsWith, Some("0xde"), None, false, &[0, 4]),
    Case("payload", Contains, Some("DEAD"), None, true, &[0, 4]),
    Case("payload", Contains, Some("DEAD"), None, false, &[]),
    Case("payload", Equals, Some("0x"), None, false, &[1]),
    Case("payload", EndsWith, Some("ff"), None, false, &[5]),
    Case(
        "payload",
        NotContains,
        Some("dead"),
        None,
        false,
        &[1, 3, 5],
    ),
    Case("payload", IsNull, None, None, false, &[2]),
    // struct: row 4 is a null struct
    Case("st", Contains, Some("日本"), None, false, &[3]),
    Case(
        "st",
        Equals,
        Some("{\"a\":1,\"b\":\"x\"}"),
        None,
        false,
        &[0],
    ),
    Case("st", NotContains, Some("x"), None, false, &[1, 2, 3, 5]),
    Case("st", Contains, Some("\"A\":NULL"), None, true, &[1]),
    Case("st", IsNull, None, None, false, &[4]),
    Case("st", NotNull, None, None, false, &[0, 1, 2, 3, 5]),
    // list: [[1,2], [], [null,7], null, [9], [1,2]]
    Case("li", Contains, Some("7"), None, false, &[2]),
    Case("li", Equals, Some("[1,2]"), None, false, &[0, 5]),
    Case("li", Equals, Some("[]"), None, false, &[1]),
    Case("li", Contains, Some("null"), None, false, &[2]),
    Case("li", NotEquals, Some("[1,2]"), None, false, &[1, 2, 4]),
    Case("li", IsNull, None, None, false, &[3]),
    // map: [{a:1}, {}, {k:null,z:2}, null, {a:1}, {a:1}]
    Case("mp", Contains, Some("\"z\""), None, false, &[2]),
    Case("mp", Equals, Some("{}"), None, false, &[1]),
    Case("mp", Contains, Some("\"a\":1"), None, false, &[0, 4, 5]),
    Case("mp", IsNull, None, None, false, &[3]),
];

#[test]
fn shared_cases_over_parquet() {
    let b = load("types.parquet");
    check("types.parquet", &b, SHARED);
}

#[test]
fn shared_cases_over_avro() {
    let b = load("types.avro");
    check("types.avro", &b, SHARED);
}

#[test]
fn parquet_only_types() {
    let b = load("types.parquet");
    check(
        "types.parquet",
        &b,
        &[
            // uint64: [1, u32::MAX, null, 1, 0, 9]
            Case("u64", Equals, Some("1"), None, false, &[0, 3]),
            Case("u64", Gt, Some("4294967294"), None, false, &[1]),
            Case("u64", Gt, Some("-1"), None, false, &[0, 1, 3, 4, 5]),
            Case(
                "u64",
                Lt,
                Some("18446744073709551616"),
                None,
                false,
                &[0, 1, 3, 4, 5],
            ),
            // half float: [1.5, NaN, inf, -inf, null, 0.25]
            Case("f16", Equals, Some("0.25"), None, false, &[5]),
            Case("f16", Gt, Some("1"), None, false, &[0, 2]),
            Case("f16", NotEquals, Some("0.25"), None, false, &[0, 2, 3]),
            // a column with only nulls
            Case("all_null", IsNull, None, None, false, &[0, 1, 2, 3, 4, 5]),
            Case("all_null", NotNull, None, None, false, &[]),
            Case("all_null", Equals, Some("1"), None, false, &[]),
            Case("all_null", NotEquals, Some("1"), None, false, &[]),
            Case("all_null", Between, Some("0"), Some("9"), false, &[]),
            Case(
                "long_s",
                Contains,
                Some("0123456789abcdef0123456789abcdef"),
                None,
                false,
                &[2],
            ),
            Case("long_s", Equals, Some("short"), None, false, &[0, 4]),
        ],
    );
}

#[test]
fn avro_only_types() {
    let b = load("types.avro");
    check(
        "types.avro",
        &b,
        &[
            // string column with only nulls, and the Null type
            Case("all_null", IsNull, None, None, false, &[0, 1, 2, 3, 4, 5]),
            Case("all_null", NotNull, None, None, false, &[]),
            Case("all_null", Contains, Some("x"), None, false, &[]),
            Case("all_null", NotContains, Some("x"), None, false, &[]),
            Case("only_null", IsNull, None, None, false, &[0, 1, 2, 3, 4, 5]),
            Case("only_null", NotNull, None, None, false, &[]),
            Case("only_null", Contains, Some("x"), None, false, &[]),
            // enum, uuid and time of day are matched on their text
            Case("color", Equals, Some("red"), None, true, &[0, 3]),
            Case("uid", EndsWith, Some("0"), None, false, &[0, 2, 4]),
            Case(
                "time_ms",
                StartsWith,
                Some("01:02:03"),
                None,
                false,
                &[1, 4],
            ),
            // union text
            Case("choice", Contains, Some("text"), None, false, &[1, 4]),
        ],
    );
}

#[test]
fn null_and_nan_never_match_any_comparison() {
    let b = load("types.parquet");
    let one =
        |col: &str, op: Op, v: &str| run(&b, &[flt(col, op, Some(v), Some(v), false)]).unwrap();
    // Row 2 is null in all of these columns.
    for (col, v) in [
        ("i32", "0"),
        ("i64", "0"),
        ("price", "0"),
        ("day", "2000-01-01"),
        ("ts_ms_utc", "2000-01-01"),
    ] {
        let null_row = if col == "i64" { 1 } else { 2 };
        for op in [Equals, NotEquals, Lt, Le, Gt, Ge, Between] {
            assert!(
                !one(col, op, v).contains(&null_row),
                "{col} {op:?}: null matched"
            );
        }
    }
    for col in ["f32", "f64"] {
        for op in [Equals, NotEquals, Lt, Le, Gt, Ge, Between] {
            for v in ["0", "1.5", "inf", "-inf"] {
                let rows = one(col, op, v);
                assert!(!rows.contains(&1), "{col} {op:?} {v}: NaN matched");
                assert!(!rows.contains(&4), "{col} {op:?} {v}: null matched");
            }
        }
    }
    for op in [
        Contains,
        NotContains,
        Equals,
        NotEquals,
        StartsWith,
        EndsWith,
    ] {
        assert!(!one("s", op, "x").contains(&5), "s {op:?}: null matched");
        assert!(!one("st", op, "x").contains(&4), "st {op:?}: null matched");
    }
    assert_eq!(
        run(&b, &[flt("i32", IsNull, None, None, false)]).unwrap(),
        vec![2]
    );
}

#[test]
fn filters_combine_with_and() {
    let b = load("types.parquet");
    let both = run(
        &b,
        &[
            flt("s", Contains, Some("o"), None, false),
            flt("i32", Ge, Some("3"), None, false),
        ],
    )
    .unwrap();
    assert_eq!(both, vec![4]);
    let none = run(
        &b,
        &[
            flt("s", Contains, Some("l"), None, false),
            flt("i32", Gt, Some("0"), None, false),
        ],
    )
    .unwrap();
    assert!(none.is_empty());
}

#[test]
fn empty_filter_list_matches_every_row() {
    let b = load("types.parquet");
    assert_eq!(run(&b, &[]).unwrap(), vec![0, 1, 2, 3, 4, 5]);
    let empty = b.slice(0, 0);
    assert!(run(&empty, &[flt("s", IsNull, None, None, false)])
        .unwrap()
        .is_empty());
}

#[test]
fn int64_above_2_pow_53_compares_exactly() {
    let big = 1i64 << 53;
    let col: ArrayRef = Arc::new(Int64Array::from(vec![
        Some(big),
        Some(big + 1),
        Some(big + 2),
        None,
        Some(i64::MAX),
        Some(i64::MIN),
    ]));
    let u: ArrayRef = Arc::new(UInt64Array::from(vec![
        Some(u64::MAX),
        Some(u64::MAX - 1),
        None,
        Some(0),
        Some(0),
        Some(0),
    ]));
    let b = RecordBatch::try_from_iter([("n", col), ("u", u)]).unwrap();
    let on = |col: &str, op: Op, v: &str, v2: Option<&str>| {
        run(&b, &[flt(col, op, Some(v), v2, false)]).unwrap()
    };
    assert_eq!(on("n", Equals, "9007199254740993", None), vec![1]);
    assert_eq!(on("n", Gt, "9007199254740992", None), vec![1, 2, 4]);
    assert_eq!(on("n", Lt, "9007199254740993", None), vec![0, 5]);
    assert_eq!(
        on("n", Between, "9007199254740993", Some("9007199254740994")),
        vec![1, 2]
    );
    assert_eq!(on("n", Equals, "9223372036854775807", None), vec![4]);
    assert_eq!(on("n", Equals, "-9223372036854775808", None), vec![5]);
    assert_eq!(on("u", Equals, "18446744073709551615", None), vec![0]);
    assert_eq!(on("u", Ge, "18446744073709551614", None), vec![0, 1]);
}

#[test]
fn decimal_compares_by_scale() {
    let d: ArrayRef = Arc::new(
        Decimal128Array::from(vec![
            Some(5),
            Some(-5),
            Some(12_345),
            None,
            Some(0),
            Some(10),
        ])
        .with_precision_and_scale(20, 3)
        .unwrap(),
    );
    let b = RecordBatch::try_from_iter([("d", d)]).unwrap();
    let on = |op: Op, v: &str| run(&b, &[flt("d", op, Some(v), None, false)]).unwrap();
    assert_eq!(on(Equals, "0.005"), vec![0]);
    assert_eq!(on(Equals, "0.0050"), vec![0]);
    assert_eq!(on(Equals, "0.01"), vec![5]);
    assert_eq!(on(Equals, "12.345"), vec![2]);
    assert_eq!(on(Equals, ".005"), vec![0]);
    assert_eq!(on(Lt, "0.005"), vec![1, 4]);
    assert_eq!(on(Gt, "0.0049999"), vec![0, 2, 5]);
    assert_eq!(on(Ge, "-0.005"), vec![0, 1, 2, 4, 5]);
    assert_eq!(on(Equals, "-0"), vec![4]);
    assert_eq!(on(Equals, "0.0000"), vec![4]);
}

#[test]
fn errors_name_the_column() {
    let b = load("types.parquet");
    let err = |f: Filter| match run(&b, &[f]) {
        Err(ViewerError::Io(m)) => m,
        other => panic!("expected Io, got {other:?}"),
    };
    // unknown column
    assert!(err(flt("nope", Equals, Some("1"), None, false)).contains("nope"));
    // operator that does not suit the type: names column, operator and type
    let m = err(flt("i32", Contains, Some("1"), None, false));
    assert!(
        m.contains("i32") && m.contains("contains") && m.contains("Int32"),
        "{m}"
    );
    let m = err(flt("s", Lt, Some("a"), None, false));
    assert!(
        m.contains("'s'") && m.contains("lt") && m.contains("Utf8"),
        "{m}"
    );
    assert!(err(flt("s", IsTrue, None, None, false)).contains("'s'"));
    assert!(err(flt("flag", Equals, Some("true"), None, false)).contains("flag"));
    assert!(err(flt("payload", Between, Some("a"), Some("b"), false)).contains("payload"));
    assert!(err(flt("st", Gt, Some("a"), None, false)).contains("st"));
    // value that does not parse
    let m = err(flt("i32", Equals, Some("abc"), None, false));
    assert!(
        m.contains("i32") && m.contains("abc") && m.contains("equals"),
        "{m}"
    );
    assert!(err(flt("i32", Equals, Some("1.5"), None, false)).contains("i32"));
    assert!(err(flt("i32", Between, Some("1"), Some("x"), false)).contains("'x'"));
    assert!(err(flt("f64", Lt, Some(""), None, false)).contains("f64"));
    assert!(err(flt("price", Equals, Some("1e3"), None, false)).contains("price"));
    assert!(err(flt("price", Equals, Some("."), None, false)).contains("price"));
    assert!(err(flt("day", Equals, Some("2024-02-30"), None, false)).contains("day"));
    assert!(err(flt(
        "day",
        Equals,
        Some("2024-01-01T00:00:00Z"),
        None,
        false
    ))
    .contains("day"));
    assert!(err(flt("ts_ms_utc", Equals, Some("yesterday"), None, false)).contains("ts_ms_utc"));
    assert!(err(flt(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01T25:00:00"),
        None,
        false
    ))
    .contains("ts_ms_utc"));
    assert!(err(flt(
        "ts_ms_utc",
        Equals,
        Some("2024-01-01T00:00:00+2"),
        None,
        false
    ))
    .contains("ts_ms_utc"));
    // missing value
    let m = err(flt("i32", Equals, None, None, false));
    assert!(m.contains("i32") && m.contains("needs a value"), "{m}");
    assert!(err(flt("i32", Between, Some("1"), None, false)).contains("i32"));
    assert!(err(flt("s", Contains, None, None, false)).contains("'s'"));
}

#[test]
fn an_error_in_any_filter_fails_the_call() {
    let b = load("types.parquet");
    let r = run(
        &b,
        &[
            flt("s", IsNull, None, None, false),
            flt("i32", Equals, Some("x"), None, false),
        ],
    );
    assert!(matches!(r, Err(ViewerError::Io(m)) if m.contains("i32")));
}

#[test]
fn op_names_on_the_wire() {
    let all = [
        (Contains, "contains"),
        (NotContains, "not_contains"),
        (Equals, "equals"),
        (NotEquals, "not_equals"),
        (StartsWith, "starts_with"),
        (EndsWith, "ends_with"),
        (Lt, "lt"),
        (Le, "le"),
        (Gt, "gt"),
        (Ge, "ge"),
        (Between, "between"),
        (IsNull, "is_null"),
        (NotNull, "not_null"),
        (IsTrue, "is_true"),
        (IsFalse, "is_false"),
    ];
    for (op, name) in all {
        assert_eq!(Op::from_wire(name), Some(op));
        assert_eq!(op.wire_name(), name);
    }
    assert_eq!(Op::from_wire("Contains"), None);
    assert_eq!(Op::from_wire("like"), None);
    assert_eq!(Op::from_wire(""), None);
}

fn big_batch(rows: usize) -> RecordBatch {
    let n: ArrayRef = Arc::new(Int64Array::from_iter(
        (0..rows as i64).map(|i| (i % 11 != 0).then_some(i % 7)),
    ));
    let s: ArrayRef = Arc::new(StringArray::from_iter(
        (0..rows).map(|i| (i % 13 != 0).then(|| format!("Row-{}", i % 5))),
    ));
    let f: ArrayRef = Arc::new(Float64Array::from_iter((0..rows).map(|i| {
        if i % 17 == 0 {
            f64::NAN
        } else {
            (i % 3) as f64
        }
    })));
    let b: ArrayRef = Arc::new(BooleanArray::from_iter(
        (0..rows).map(|i| (i % 19 != 0).then_some(i % 2 == 0)),
    ));
    RecordBatch::try_from_iter([("n", n), ("s", s), ("f", f), ("b", b)]).unwrap()
}

#[test]
fn spans_several_chunks() {
    let rows = CHUNK_ROWS * 2 + 12_345;
    let b = big_batch(rows);
    let got = run(
        &b,
        &[
            flt("n", Equals, Some("3"), None, false),
            flt("s", StartsWith, Some("row-"), None, true),
            flt("f", Lt, Some("2"), None, false),
            flt("b", IsTrue, None, None, false),
        ],
    )
    .unwrap();
    let want: Vec<usize> = (0..rows)
        .filter(|&i| {
            i % 11 != 0
                && i % 7 == 3
                && i % 13 != 0
                && i % 17 != 0
                && i % 3 < 2
                && i % 19 != 0
                && i % 2 == 0
        })
        .collect();
    assert!(!want.is_empty());
    assert_eq!(got, want);
}

#[test]
fn nested_column_is_rendered_in_windows_and_matches_across_them() {
    let rows: usize = 5_000;
    let mut lb = ListBuilder::new(Int32Builder::new());
    for i in 0..rows {
        if i % 10 == 9 {
            lb.append(false);
        } else {
            lb.values().append_value(i as i32);
            lb.values().append_value(-1);
            lb.append(true);
        }
    }
    let col: ArrayRef = Arc::new(lb.finish());
    let b = RecordBatch::try_from_iter([("l", col)]).unwrap();
    let got = run(&b, &[flt("l", Equals, Some("[4321,-1]"), None, false)]).unwrap();
    assert_eq!(got, vec![4321]);
    let got = run(&b, &[flt("l", StartsWith, Some("[1,"), None, false)]).unwrap();
    assert_eq!(got, vec![1]);
    let got = run(&b, &[flt("l", IsNull, None, None, false)]).unwrap();
    assert_eq!(got.len(), 500);
    let got = run(&b, &[flt("l", EndsWith, Some("999,-1]"), None, false)]).unwrap();
    assert_eq!(
        got,
        vec![999, 1999, 2999, 3999, 4999]
            .into_iter()
            .filter(|i| i % 10 != 9)
            .collect::<Vec<_>>()
    );
}

#[test]
fn cancel_before_the_first_chunk() {
    let b = big_batch(CHUNK_ROWS * 3);
    let flag = AtomicBool::new(true);
    let r = evaluate(&b, &[flt("n", Equals, Some("3"), None, false)], &flag);
    assert_eq!(r.unwrap_err(), ViewerError::Cancelled);
}

/// A list batch of `rows` rows, each `[i,7]`, as one nested column.
fn list_batch(rows: usize) -> RecordBatch {
    let mut lb = ListBuilder::new(Int32Builder::new());
    for i in 0..rows {
        lb.values().append_value(i as i32);
        lb.values().append_value(7);
        lb.append(true);
    }
    RecordBatch::try_from_iter([("l", Arc::new(lb.finish()) as ArrayRef)]).unwrap()
}

#[test]
fn cancel_is_polled_per_render_window_of_a_single_chunk() {
    // 3,000 rows are one chunk and three render windows. The flag is set
    // before the second poll, which can only be the first window's.
    let b = list_batch(3_000);
    let flag = AtomicBool::new(false);
    let mut seen = 0;
    let r = evaluate_with_hook(
        &b,
        &[flt("l", Contains, Some("zzz"), None, false)],
        &flag,
        &mut |n| {
            seen = n;
            if n == 2 {
                flag.store(true, Ordering::Relaxed);
            }
        },
    );
    assert_eq!(r.unwrap_err(), ViewerError::Cancelled);
    assert_eq!(seen, 2);
}

#[test]
fn cancel_between_chunks() {
    let b = big_batch(CHUNK_ROWS * 3);
    let flag = AtomicBool::new(false);
    let mut seen = 0;
    let r = evaluate_with_hook(
        &b,
        &[flt("n", Equals, Some("3"), None, false)],
        &flag,
        &mut |n| {
            seen = n;
            if n == 2 {
                flag.store(true, Ordering::Relaxed);
            }
        },
    );
    assert_eq!(r.unwrap_err(), ViewerError::Cancelled);
    assert_eq!(seen, 2, "stopped at the second chunk");
    // Without the flag all three chunks are polled.
    let flag = AtomicBool::new(false);
    let mut polls = 0;
    evaluate_with_hook(
        &b,
        &[flt("n", IsNull, None, None, false)],
        &flag,
        &mut |n| polls = n,
    )
    .unwrap();
    assert_eq!(polls, 3);
}

#[test]
fn cancel_before_the_first_window() {
    let b = list_batch(10);
    let flag = AtomicBool::new(true);
    let r = evaluate(&b, &[flt("l", Contains, Some("1"), None, false)], &flag);
    assert_eq!(r.unwrap_err(), ViewerError::Cancelled);
}

#[test]
fn long_nested_cells_are_matched_on_their_whole_text() {
    // Each list is far longer than the 10,000 characters the grid shows.
    let mut lb = ListBuilder::new(Int32Builder::new());
    for row in 0..3 {
        for k in 0..5_000 {
            lb.values()
                .append_value(if row == 1 && k == 4_999 { 424_242 } else { 1 });
        }
        lb.append(true);
    }
    lb.append(false);
    let b = RecordBatch::try_from_iter([("l", Arc::new(lb.finish()) as ArrayRef)]).unwrap();
    let on = |op: Op, v: &str| run(&b, &[flt("l", op, Some(v), None, false)]).unwrap();
    assert_eq!(on(EndsWith, "]"), vec![0, 1, 2]);
    assert_eq!(on(EndsWith, ",424242]"), vec![1]);
    assert_eq!(on(Contains, "424242"), vec![1]);
    assert_eq!(on(NotContains, "424242"), vec![0, 2]);
    assert_eq!(on(EndsWith, "…"), Vec::<usize>::new());
    assert_eq!(on(StartsWith, "[1,1,"), vec![0, 1, 2]);

    // The same for a struct and for binary (hex) cells.
    let long = "ab".repeat(20_000);
    let st: ArrayRef = Arc::new(arrow::array::StructArray::from(vec![(
        Arc::new(Field::new("t", arrow::datatypes::DataType::Utf8, true)),
        Arc::new(StringArray::from(vec![format!("{long}END"), long.clone()])) as ArrayRef,
    )]));
    let bin: ArrayRef = Arc::new(arrow::array::BinaryArray::from_vec(vec![
        &[0xAB; 8_000][..],
        &[0xCD; 8_000][..],
    ]));
    let b = RecordBatch::try_from_iter([("st", st), ("bin", bin)]).unwrap();
    assert_eq!(
        run(&b, &[flt("st", Contains, Some("END"), None, false)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("st", NotContains, Some("END"), None, false)]).unwrap(),
        vec![1]
    );
    assert_eq!(
        run(&b, &[flt("st", EndsWith, Some("END\"}"), None, false)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("bin", EndsWith, Some("abab"), None, false)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("bin", EndsWith, Some("cdcd"), None, false)]).unwrap(),
        vec![1]
    );
}

fn strs(vals: &[Option<&str>]) -> RecordBatch {
    let a: ArrayRef = Arc::new(StringArray::from(vals.to_vec()));
    RecordBatch::try_from_iter([("s", a)]).unwrap()
}

#[test]
fn ignore_case_is_simple_lowercasing_of_both_sides() {
    let ic =
        |b: &RecordBatch, op: Op, v: &str| run(b, &[flt("s", op, Some(v), None, true)]).unwrap();
    // ASCII cell and needle (no allocation path), all operators.
    let b = strs(&[
        Some("Hello World"),
        Some("hello"),
        Some(""),
        None,
        Some("HELP"),
    ]);
    assert_eq!(ic(&b, Contains, "LO W"), vec![0]);
    assert_eq!(ic(&b, NotContains, "LO W"), vec![1, 2, 4]);
    assert_eq!(ic(&b, Equals, "HELLO"), vec![1]);
    assert_eq!(ic(&b, NotEquals, "HELLO"), vec![0, 2, 4]);
    assert_eq!(ic(&b, StartsWith, "hel"), vec![0, 1, 4]);
    assert_eq!(ic(&b, EndsWith, "LD"), vec![0]);
    assert_eq!(ic(&b, Contains, ""), vec![0, 1, 2, 4]);
    // Non-ASCII: lower-casing, not case folding.
    let b = strs(&[
        Some("STRASSE"),
        Some("straße"),
        Some("ΟΔΟΣ"),
        Some("İ"),
        Some("Éa"),
    ]);
    assert_eq!(ic(&b, Equals, "straße"), vec![1], "ß only matches ß");
    assert_eq!(ic(&b, Contains, "SS"), vec![0], "ß is not read as ss");
    assert_eq!(
        ic(&b, Equals, "οδος"),
        vec![2],
        "final sigma is lower-cased in context"
    );
    assert_eq!(ic(&b, Equals, "οδοσ"), Vec::<usize>::new());
    assert_eq!(
        ic(&b, Equals, "i\u{307}"),
        vec![3],
        "İ lower-cases to i + combining dot"
    );
    assert_eq!(ic(&b, StartsWith, "éA"), vec![4]);
    // A non-ASCII needle against ASCII cells takes the general path.
    let b = strs(&[Some("cafe"), Some("CAFÉ")]);
    assert_eq!(ic(&b, Contains, "É"), vec![1]);
}

#[test]
fn text_edge_cases() {
    let b = strs(&[Some("ab"), Some(""), Some("a\0b"), None]);
    let on = |op: Op, v: &str, ic: bool| run(&b, &[flt("s", op, Some(v), None, ic)]).unwrap();
    // A needle longer than the cell.
    assert_eq!(on(StartsWith, "abc", false), Vec::<usize>::new());
    assert_eq!(on(EndsWith, "xab", false), Vec::<usize>::new());
    assert_eq!(on(StartsWith, "ABC", true), Vec::<usize>::new());
    assert_eq!(on(EndsWith, "XAB", true), Vec::<usize>::new());
    assert_eq!(on(Contains, "abc", true), Vec::<usize>::new());
    assert_eq!(on(NotContains, "abc", false), vec![0, 1, 2]);
    // NUL bytes in the cell and in the needle.
    assert_eq!(on(Contains, "\0", false), vec![2]);
    assert_eq!(on(Equals, "a\0b", false), vec![2]);
    assert_eq!(on(Contains, "a\0", true), vec![2]);
    assert_eq!(on(StartsWith, "a\0b", false), vec![2]);
}

#[test]
fn string_view_and_dictionary_columns() {
    use arrow::array::{DictionaryArray, StringViewArray};
    use arrow::datatypes::Int8Type;
    let view: ArrayRef = Arc::new(StringViewArray::from(vec![
        Some("Alpha"),
        None,
        Some("beta, a long string that does not fit inline"),
    ]));
    let dict: DictionaryArray<Int8Type> = vec![Some("x"), Some("y"), None, Some("x")]
        .into_iter()
        .collect();
    let b = RecordBatch::try_from_iter([("v", view)]).unwrap();
    assert_eq!(
        run(&b, &[flt("v", Contains, Some("lpha"), None, false)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("v", EndsWith, Some("inline"), None, false)]).unwrap(),
        vec![2]
    );
    assert_eq!(
        run(&b, &[flt("v", Equals, Some("ALPHA"), None, true)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("v", IsNull, None, None, false)]).unwrap(),
        vec![1]
    );
    assert_eq!(
        run(&b, &[flt("v", NotContains, Some("a"), None, false)]).unwrap(),
        Vec::<usize>::new()
    );
    let b = RecordBatch::try_from_iter([("d", Arc::new(dict) as ArrayRef)]).unwrap();
    assert_eq!(
        run(&b, &[flt("d", Equals, Some("x"), None, false)]).unwrap(),
        vec![0, 3]
    );
    assert_eq!(
        run(&b, &[flt("d", NotEquals, Some("x"), None, false)]).unwrap(),
        vec![1]
    );
    assert_eq!(
        run(&b, &[flt("d", IsNull, None, None, false)]).unwrap(),
        vec![2]
    );
    assert_eq!(
        run(&b, &[flt("d", NotNull, None, None, false)]).unwrap(),
        vec![0, 1, 3]
    );
}

#[test]
fn fractional_seconds_past_nanoseconds_are_cut() {
    let b = load("types.parquet");
    let on = |v: &str| run(&b, &[flt("ts_ms_utc", Equals, Some(v), None, false)]).unwrap();
    assert_eq!(on("2024-01-01T00:00:00.1230000000000Z"), vec![0, 4]);
    assert_eq!(on("2024-01-01T00:00:00.123999999999Z"), Vec::<usize>::new());
    assert!(run(
        &b,
        &[flt(
            "ts_ms_utc",
            Equals,
            Some("2024-01-01T00:00:00.Z"),
            None,
            false
        )]
    )
    .is_err());
}

#[test]
fn large_utf8_and_int8_columns() {
    let s: ArrayRef = Arc::new(arrow::array::LargeStringArray::from(vec![
        Some("Abc"),
        None,
        Some("xyz"),
    ]));
    let i: ArrayRef = Arc::new(arrow::array::Int8Array::from(vec![
        Some(-3),
        None,
        Some(100),
    ]));
    let b = RecordBatch::try_from_iter([("s", s), ("i", i)]).unwrap();
    assert_eq!(
        run(&b, &[flt("s", Contains, Some("b"), None, false)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("s", Equals, Some("ABC"), None, true)]).unwrap(),
        vec![0]
    );
    assert_eq!(
        run(&b, &[flt("s", NotEquals, Some("Abc"), None, false)]).unwrap(),
        vec![2]
    );
    assert_eq!(
        run(&b, &[flt("i", Gt, Some("1000"), None, false)]).unwrap(),
        Vec::<usize>::new()
    );
    assert_eq!(
        run(&b, &[flt("i", Ge, Some("-3"), None, false)]).unwrap(),
        vec![0, 2]
    );
}
