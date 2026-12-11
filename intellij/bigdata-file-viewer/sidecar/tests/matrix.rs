//! Format and type matrix: every readable fixture, every column, sorted
//! ascending, descending and off through `Session`.

use std::sync::atomic::AtomicBool;

use bdfv_sidecar::limits::PAGE_BUDGET_BYTES;
use bdfv_sidecar::session::Session;
use bdfv_sidecar::sort::Dir;
use bdfv_sidecar::testsupport::{cells, fixture, READABLE};

type Row = Vec<Option<String>>;

fn open(name: &str) -> Session {
    Session::open(&fixture(name), 10_000, &AtomicBool::new(false)).unwrap()
}

/// Distinct keys in order of first appearance, nulls skipped.
fn groups(rows: &[Row], col: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in rows {
        if let Some(k) = &r[col] {
            if out.last() != Some(k) {
                out.push(k.clone());
            }
        }
    }
    out
}

fn check_sorted(file: &[Row], got: &[Row], col: usize, numeric: bool, dir: Dir, what: &str) {
    // A permutation of the file rows.
    let mut a = file.to_vec();
    let mut b = got.to_vec();
    a.sort();
    b.sort();
    assert_eq!(a, b, "{what}: not a permutation");

    // Nulls last.
    let first_null = got.iter().position(|r| r[col].is_none());
    if let Some(p) = first_null {
        assert!(
            got[p..].iter().all(|r| r[col].is_none()),
            "{what}: a value follows a null"
        );
    }
    assert_eq!(
        got.iter().filter(|r| r[col].is_none()).count(),
        file.iter().filter(|r| r[col].is_none()).count(),
        "{what}: null count changed"
    );

    // Ties keep file order: for each key the rows appear as in the file.
    let mut keys: Vec<&String> = got.iter().filter_map(|r| r[col].as_ref()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let want: Vec<&Row> = file.iter().filter(|r| r[col].as_ref() == Some(k)).collect();
        let have: Vec<&Row> = got.iter().filter(|r| r[col].as_ref() == Some(k)).collect();
        assert_eq!(want, have, "{what}: ties for {k:?} lost file order");
    }

    // Numeric columns are monotonic.
    if numeric {
        let vals: Vec<f64> = got
            .iter()
            .filter_map(|r| r[col].as_ref())
            .map(|t| t.parse::<f64>().unwrap_or_else(|_| panic!("{what}: {t:?}")))
            .collect();
        for w in vals.windows(2) {
            let ord = w[0].total_cmp(&w[1]);
            let ok = match dir {
                Dir::Asc => ord.is_le(),
                Dir::Desc => ord.is_ge(),
            };
            assert!(ok, "{what}: {} before {}", w[0], w[1]);
        }
    }
}

#[test]
fn every_column_sorts_asc_desc_and_off_in_every_fixture() {
    let mut checked = 0;
    for name in READABLE {
        let mut s = open(name);
        let info = s.info();
        let n = info.loaded;
        let file = cells(&s.try_page(0, n, PAGE_BUDGET_BYTES).unwrap());
        assert_eq!(file.len(), n);
        for (col, (cname, ty)) in info.columns.iter().enumerate() {
            let numeric =
                ty.starts_with("Int") || ty.starts_with("UInt") || ty.starts_with("Float");
            let mut by_dir = Vec::new();
            for dir in [Dir::Asc, Dir::Desc] {
                let what = format!("{name} {cname} {dir:?}");
                s.sort(Some((cname, dir))).unwrap();
                let got = cells(&s.try_page(0, n, PAGE_BUDGET_BYTES).unwrap());
                check_sorted(&file, &got, col, numeric, dir, &what);
                by_dir.push(got);
            }
            // Descending is ascending with the key groups reversed.
            let mut asc_groups = groups(&by_dir[0], col);
            asc_groups.reverse();
            assert_eq!(
                asc_groups,
                groups(&by_dir[1], col),
                "{name} {cname}: desc is not the reverse of asc"
            );
            s.sort(None).unwrap();
            assert_eq!(
                cells(&s.try_page(0, n, PAGE_BUDGET_BYTES).unwrap()),
                file,
                "{name} {cname}: off != file order"
            );
            checked += 1;
        }
    }
    assert!(checked > 80, "only {checked} columns checked");
}

#[test]
fn unknown_sort_column_keeps_the_previous_order() {
    let mut s = open("flat.parquet");
    s.sort(Some(("score", Dir::Desc))).unwrap();
    let before = cells(&s.try_page(0, 5, PAGE_BUDGET_BYTES).unwrap());
    assert!(s.sort(Some(("nope", Dir::Asc))).is_err());
    assert_eq!(cells(&s.try_page(0, 5, PAGE_BUDGET_BYTES).unwrap()), before);
}

fn col_text(
    rows: &[Row],
    info: &bdfv_sidecar::session::OpenInfo,
    name: &str,
) -> Vec<Option<String>> {
    let c = info.columns.iter().position(|(n, _)| n == name).unwrap();
    rows.iter().map(|r| r[c].clone()).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn types_fixture_values_match_in_both_formats() {
    for name in ["types.parquet", "types.avro"] {
        let sess = open(name);
        let info = sess.info();
        assert_eq!(info.loaded, 6, "{name}");
        let rows = cells(&sess.try_page(0, 6, PAGE_BUDGET_BYTES).unwrap());
        let col = |n: &str| col_text(&rows, &info, n);

        let strs = col("s");
        assert_eq!(strs[0], s(""), "{name}: empty string");
        assert_eq!(strs[2], s("héllo wörld"), "{name}");
        assert_eq!(strs[3], s("日本語テキスト"), "{name}");
        assert!(
            strs[4].as_ref().unwrap().starts_with("emoji 😀🎉"),
            "{name}"
        );
        assert_eq!(strs[5], None, "{name}");
        let long = col("long_s")[2].clone().unwrap();
        // Cells are cut at MAX_CELL_CHARS chars and end in an ellipsis.
        assert_eq!(long.chars().count(), 10_001, "{name}: long string cut");
        assert!(long.ends_with('…'), "{name}");

        for f in ["f32", "f64"] {
            let v = col(f);
            assert_eq!(v[0], s("1.5"), "{name} {f}");
            assert_eq!(v[1], s("NaN"), "{name} {f}");
            assert_eq!(v[2], s("inf"), "{name} {f}");
            assert_eq!(v[3], s("-inf"), "{name} {f}");
            assert_eq!(v[4], None, "{name} {f}");
        }
        assert_eq!(col("i32")[4], s("2147483647"), "{name}");
        assert_eq!(col("i64")[0], s("10000000000"), "{name}");
        assert_eq!(col("flag")[..3], [s("true"), s("false"), None], "{name}");
        assert_eq!(col("ts_ms_utc")[0], s("2024-01-01T00:00:00.123Z"), "{name}");
        assert_eq!(
            col("ts_ms_local")[0],
            s("2024-01-01T00:00:00.123"),
            "{name}"
        );
        assert_eq!(
            col("ts_us_utc")[0],
            s("2024-01-01T00:00:00.123007Z"),
            "{name}"
        );
        assert_eq!(
            col("ts_us_local")[0],
            s("2024-01-01T00:00:00.123007"),
            "{name}"
        );
        assert_eq!(col("day")[0], s("2024-01-01"), "{name}");
        assert_eq!(col("price")[0], s("123.45"), "{name}");
        assert_eq!(col("payload")[0], s("0xdead"), "{name}");
        assert_eq!(col("payload")[1], s("0x"), "{name}");
        assert_eq!(col("st")[0], s(r#"{"a":1,"b":"x"}"#), "{name}");
        assert_eq!(col("st")[4], None, "{name}");
        assert_eq!(col("li")[0], s("[1,2]"), "{name}");
        assert_eq!(col("li")[1], s("[]"), "{name}");
        assert_eq!(col("li")[2], s("[null,7]"), "{name}");
        assert_eq!(col("li")[3], None, "{name}");
        assert_eq!(col("mp")[0], s(r#"{"a":1}"#), "{name}");
        assert_eq!(col("mp")[1], s("{}"), "{name}");
        assert_eq!(col("mp")[2], s(r#"{"k":null,"z":2}"#), "{name}");
        assert_eq!(col("mp")[3], None, "{name}");
        assert!(col("all_null").iter().all(Option::is_none), "{name}");
    }
}

#[test]
fn parquet_only_and_avro_only_types() {
    // Float16 and UInt64 exist only in Parquet; the plugin decodes only
    // 32/64-bit floats, so the half float must come out as Float32.
    let sess = open("types.parquet");
    let info = sess.info();
    let page = sess.try_page(0, 6, PAGE_BUDGET_BYTES).unwrap();
    let f16 = page.schema().index_of("f16").unwrap();
    assert_eq!(
        page.column(f16).data_type(),
        &arrow::datatypes::DataType::Float32
    );
    let rows = cells(&page);
    let v = col_text(&rows, &info, "f16");
    assert_eq!(v[0], s("1.5"));
    assert_eq!(v[1], s("NaN"));
    assert_eq!(v[2], s("inf"));
    assert_eq!(v[3], s("-inf"));
    assert_eq!(v[4], None);
    assert_eq!(v[5], s("0.25"));
    assert_eq!(col_text(&rows, &info, "u64")[1], s("4294967295"));

    // Enum, union, fixed, uuid, time and the recursive type are Avro only.
    let sess = open("types.avro");
    let info = sess.info();
    let rows = cells(&sess.try_page(0, 6, PAGE_BUDGET_BYTES).unwrap());
    let col = |n: &str| col_text(&rows, &info, n);
    assert_eq!(col("color")[..3], [s("RED"), s("GREEN"), s("BLUE")]);
    assert_eq!(col("choice")[..3], [None, s("\"text\""), s("42")]);
    assert_eq!(col("fx")[1], s("0x01ab"));
    assert_eq!(col("uid")[0], s("12345678-9abc-def0-1234-56789abcdef0"));
    assert_eq!(col("time_ms")[1], s("01:02:03.004"));
    assert_eq!(col("tree")[0], s(r#"{"v":0,"next":null}"#));
    assert_eq!(col("tree")[1], s(r#"{"v":1,"next":{"v":101,"next":null}}"#));
    assert!(col("only_null").iter().all(Option::is_none));
}

#[test]
fn filter_and_sort_agree_between_parquet_and_avro() {
    use bdfv_sidecar::filter::{Filter, Op};
    use std::sync::atomic::AtomicBool;
    let f = |column: &str, op, value: Option<&str>| Filter {
        column: column.to_string(),
        op,
        value: value.map(str::to_string),
        value2: None,
        ignore_case: false,
    };
    let never = AtomicBool::new(false);
    let mut seen = Vec::new();
    for name in ["types.parquet", "types.avro"] {
        let mut sess = open(name);
        let n = sess.filter(&[f("s", Op::NotNull, None)], &never).unwrap();
        assert_eq!(n, 5, "{name}: row 5 has a null s");
        assert_eq!(sess.info().matched, 5, "{name}");
        sess.sort(Some(("s", Dir::Desc))).unwrap();
        assert_eq!(sess.mask_evaluations(), 1, "{name}");
        let rows = cells(&sess.try_page(0, 100, PAGE_BUDGET_BYTES).unwrap());
        assert_eq!(rows.len(), 5, "{name}");
        seen.push(col_text(&rows, &sess.info(), "s"));
    }
    assert_eq!(seen[0], seen[1]);
    // Descending by text, the null dropped by the filter.
    let want: Vec<Option<String>> = [
        "日本語テキスト",
        "plain",
        "héllo wörld",
        "emoji 😀🎉👨\u{200d}👩\u{200d}👧",
        "",
    ]
    .iter()
    .map(|t| Some(t.to_string()))
    .collect();
    assert_eq!(seen[0], want);
}
