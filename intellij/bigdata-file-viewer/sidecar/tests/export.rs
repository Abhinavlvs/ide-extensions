//! Export writers: goldens, round trips, hostile content, options, cancel.

mod export_common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Date64Array, Decimal128Array, Float32Array,
    Float64Array, Int32Array, Int64Array, StringArray, StructArray, TimestampMillisecondArray,
    TimestampNanosecondArray, UInt64Array,
};
use arrow::datatypes::{DataType, Field, Fields};
use bdfv_sidecar::error::ViewerError;
use bdfv_sidecar::export::{write_export, ExportOptions, Format};
use bdfv_sidecar::filter::{Filter, Op};
use bdfv_sidecar::session::Session;
use bdfv_sidecar::sort::Dir;
use bdfv_sidecar::testsupport::{fixture, READABLE};
use export_common::*;

const FORMATS: [(Format, &str); 4] = [
    (Format::Csv, "csv"),
    (Format::Json, "json"),
    (Format::SqlMulti, "sql_multi"),
    (Format::SqlSingle, "sql_single"),
];

fn open_fixture(name: &str) -> Session {
    Session::open(&fixture(name), 1_000_000, &AtomicBool::new(false)).unwrap()
}

fn opts() -> ExportOptions {
    ExportOptions::default()
}

fn s(v: &[Option<&str>]) -> ArrayRef {
    Arc::new(StringArray::from(v.to_vec()))
}

// ------------------------------------------------------------ goldens

fn check_golden(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/export")
        .join(format!("{name}.txt"));
    if std::env::var_os("UPDATE_EXPORT_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing golden {path:?}; run with UPDATE_EXPORT_GOLDEN=1"));
    assert!(expected == actual, "golden {name} differs");
}

#[test]
fn golden_files_for_every_fixture_and_format() {
    for fx in READABLE {
        let sess = open_fixture(fx);
        for (f, w) in FORMATS {
            check_golden(&format!("{fx}.{w}"), &export(&sess, f, &opts()));
        }
    }
}

// ------------------------------------------------------------ round trips

#[test]
fn csv_round_trips_the_full_text_of_every_fixture() {
    for fx in READABLE {
        let sess = open_fixture(fx);
        let o = ExportOptions {
            neutralise_formulas: false,
            ..opts()
        };
        let rows = parse_csv(&export(&sess, Format::Csv, &o));
        let expect = view_text(&sess);
        assert_eq!(rows.len(), expect.len() + 1, "{fx}");
        assert_eq!(rows[0].len(), sess.info().columns.len(), "{fx}");
        for (got, want) in rows[1..].iter().zip(&expect) {
            let want: Vec<String> = want.iter().map(|c| c.clone().unwrap_or_default()).collect();
            assert_eq!(got, &want, "{fx}");
        }
    }
}

#[test]
fn json_round_trips_typed_values_of_every_fixture() {
    for fx in READABLE {
        let sess = open_fixture(fx);
        let v: serde_json::Value =
            serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
        let arr = v.as_array().unwrap();
        let b = sess.view_window(0, sess.view_len()).unwrap();
        let text = view_text(&sess);
        assert_eq!(arr.len(), b.num_rows(), "{fx}");
        for (r, obj) in arr.iter().enumerate() {
            let obj = obj.as_object().unwrap();
            assert_eq!(obj.len(), b.num_columns(), "{fx}");
            for (c, f) in b.schema().fields().iter().enumerate() {
                let got = &obj[f.name()];
                let want = &text[r][c];
                match (want, f.data_type()) {
                    (None, _) => assert!(got.is_null(), "{fx} {}", f.name()),
                    (Some(t), DataType::Boolean) => {
                        assert_eq!(got, &serde_json::Value::Bool(t == "true"))
                    }
                    (Some(t), dt) if dt.is_integer() => {
                        assert_eq!(got.to_string(), *t, "{fx} {}", f.name())
                    }
                    (Some(t), dt) if dt.is_floating() => match t.parse::<f64>() {
                        Ok(x) if x.is_finite() => {
                            assert_eq!(got.as_f64().unwrap(), x, "{fx} {}", f.name())
                        }
                        _ => assert_eq!(got.as_str().unwrap(), t),
                    },
                    (Some(t), _) => assert_eq!(got.as_str().unwrap(), t, "{fx} {}", f.name()),
                }
            }
        }
    }
}

#[test]
fn sql_tokenises_strictly_for_every_fixture() {
    for fx in READABLE {
        let sess = open_fixture(fx);
        let ncols = sess.info().columns.len();
        let rows = sess.view_len();
        for (f, per) in [(Format::SqlMulti, 4usize), (Format::SqlSingle, 1)] {
            let o = ExportOptions {
                rows_per_statement: per,
                table_name: "t".into(),
                ..opts()
            };
            let st = parse_sql(&export(&sess, f, &o));
            let expect_stmts = if f == Format::SqlSingle {
                rows
            } else {
                rows.div_ceil(per)
            };
            assert_eq!(st.len(), expect_stmts, "{fx}");
            assert_eq!(st.iter().map(|i| i.rows.len()).sum::<usize>(), rows);
            for i in &st {
                assert_eq!(i.columns.len(), ncols);
                assert_eq!(i.table, "t");
            }
        }
    }
}

// ------------------------------------------------------------ hostile content

fn hostile_cells() -> Vec<&'static str> {
    vec![
        "plain",
        "it's",
        "say \"hi\"",
        "a,b",
        "line1\nline2",
        "cr\rlf\r\nend",
        "back\\slash\\'",
        "'; DROP TABLE users; --",
        "=1+1",
        "+SUM(A1)",
        "-2+3",
        "@cmd",
        "\tleading tab",
        "\rleading cr",
        "emoji 😀 \u{200d} é 日本",
        "\u{2028}\u{feff}\u{7f}\u{1}",
        "",
        "  spaces  ",
    ]
}

#[test]
fn hostile_text_round_trips_in_all_formats() {
    let cells: Vec<&str> = hostile_cells()
        .into_iter()
        .filter(|c| !c.contains('\0'))
        .collect();
    let long = "x".repeat(25_000) + "😀";
    let mut v: Vec<Option<&str>> = cells.iter().map(|c| Some(*c)).collect();
    v.push(Some(long.as_str()));
    v.push(None);
    let n = v.len();
    let b = batch(vec![
        ("txt", s(&v)),
        (
            "id",
            Arc::new(Int64Array::from(
                (0..n as i64).map(|i| -i).collect::<Vec<_>>(),
            )),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);

    // CSV, neutralisation off: exact round trip (null and empty are both empty).
    let o = ExportOptions {
        neutralise_formulas: false,
        ..opts()
    };
    let rows = parse_csv(&export(&sess, Format::Csv, &o));
    for (r, want) in v.iter().enumerate() {
        assert_eq!(rows[r + 1][0], want.unwrap_or(""), "row {r}");
        assert_eq!(rows[r + 1][1], (-(r as i64)).to_string());
    }
    // CSV, neutralisation on: only the formula starters change; numbers never.
    let rows = parse_csv(&export(&sess, Format::Csv, &opts()));
    for (r, want) in v.iter().enumerate() {
        let want = want.unwrap_or("");
        let expect = if want.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            format!("'{want}")
        } else {
            want.to_string()
        };
        assert_eq!(rows[r + 1][0], expect, "row {r}");
        assert_eq!(
            rows[r + 1][1],
            (-(r as i64)).to_string(),
            "number untouched"
        );
    }
    assert!(
        rows.iter().any(|r| r[0].len() > 25_000),
        "long cell kept whole"
    );

    // JSON.
    let j: serde_json::Value = serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
    for (r, want) in v.iter().enumerate() {
        match want {
            Some(w) => assert_eq!(j[r]["txt"].as_str().unwrap(), *w),
            None => assert!(j[r]["txt"].is_null()),
        }
    }

    // SQL.
    for f in [Format::SqlMulti, Format::SqlSingle] {
        let sql = export(&sess, f, &opts());
        assert!(!sql.contains('\0'));
        let st = parse_sql(&sql);
        let all: Vec<&Vec<String>> = st.iter().flat_map(|i| &i.rows).collect();
        assert_eq!(all.len(), n);
        for (r, want) in v.iter().enumerate() {
            match want {
                Some(w) => assert_eq!(unquote_sql(&all[r][0]), *w, "row {r}"),
                None => assert_eq!(all[r][0], "NULL"),
            }
        }
    }
}

#[test]
fn long_cells_are_never_truncated() {
    let long = "ab".repeat(50_000);
    let b = batch(vec![("t", s(&[Some(long.as_str())]))]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    for (f, _) in FORMATS {
        let out = export(&sess, f, &opts());
        assert!(out.contains(&long), "{f:?}");
        assert!(!out.contains('…'), "{f:?}");
    }
}

#[test]
fn csv_formula_neutralisation_toggles_and_covers_headers() {
    let b = batch(vec![
        (
            "=evil",
            s(&[
                Some("=1"),
                Some("+1"),
                Some("-1"),
                Some("@x"),
                Some("\tx"),
                Some("\rx"),
                Some("ok"),
            ]),
        ),
        (
            "n",
            Arc::new(Int32Array::from(vec![-1, -2, -3, -4, -5, -6, -7])),
        ),
        (
            "f",
            Arc::new(Float64Array::from(vec![
                -1.5, 2.0, -0.0, 4.0, 5.0, 6.0, 7.0,
            ])),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let on = export(&sess, Format::Csv, &opts());
    assert_eq!(
        on,
        "'=evil,n,f\n'=1,-1,-1.5\n'+1,-2,2.0\n'-1,-3,-0.0\n'@x,-4,4.0\n'\tx,-5,5.0\n\"'\rx\",-6,6.0\nok,-7,7.0\n"
    );
    let off = export(
        &sess,
        Format::Csv,
        &ExportOptions {
            neutralise_formulas: false,
            ..opts()
        },
    );
    assert!(off.starts_with("=evil,n,f\n=1,-1,-1.5\n+1,-2"));
    assert!(!off.contains('\''));
}

#[test]
fn csv_lone_empty_field_is_quoted_so_the_row_survives() {
    let b = batch(vec![("a", s(&[Some("x"), None, Some("")]))]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    assert_eq!(export(&sess, Format::Csv, &opts()), "a\nx\n\"\"\n\"\"\n");
    let t = ExportOptions {
        transpose: true,
        header: false,
        ..opts()
    };
    assert_eq!(export(&sess, Format::Csv, &t), "x,,\n");
    let t = ExportOptions {
        transpose: true,
        header: false,
        ..opts()
    };
    let (_, n) = export_with(&sess, Format::Csv, &t, Some(1)).unwrap();
    assert_eq!(n, 1);
}

// ------------------------------------------------------------ typed values

#[test]
fn numbers_floats_decimals_and_booleans_per_format() {
    let dec = Decimal128Array::from(vec![
        Some(12345_i128),
        Some(-5),
        None,
        Some(99_999_999_999_999_999_999_999_999_999_999_999_i128),
    ])
    .with_precision_and_scale(38, 2)
    .unwrap();
    let b = batch(vec![
        (
            "i",
            Arc::new(Int64Array::from(vec![
                Some(i64::MAX),
                Some(i64::MIN),
                None,
                Some(0),
            ])),
        ),
        (
            "u",
            Arc::new(UInt64Array::from(vec![
                Some(u64::MAX),
                Some(0),
                None,
                Some(1),
            ])),
        ),
        (
            "f",
            Arc::new(Float64Array::from(vec![
                Some(1.5),
                Some(f64::NAN),
                Some(f64::INFINITY),
                Some(f64::NEG_INFINITY),
            ])),
        ),
        (
            "g",
            Arc::new(Float32Array::from(vec![
                Some(0.1),
                Some(1e30),
                None,
                Some(-3.0),
            ])),
        ),
        ("d", Arc::new(dec)),
        (
            "b",
            Arc::new(BooleanArray::from(vec![
                Some(true),
                Some(false),
                None,
                Some(true),
            ])),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);

    let csv = export(&sess, Format::Csv, &opts());
    let rows = parse_csv(&csv);
    assert_eq!(
        rows[1][..2],
        ["9223372036854775807", "18446744073709551615"]
    );
    assert_eq!(rows[2][2], "NaN");
    assert_eq!(rows[3][2], "inf");
    assert_eq!(rows[4][2], "-inf");
    assert_eq!(rows[1][4], "123.45");
    assert_eq!(rows[3][5], "");
    assert_eq!(rows[4][4], "999999999999999999999999999999999.99");

    let j = export(&sess, Format::Json, &opts());
    for tok in [": NaN", ":NaN", ":inf", ":-inf", ":Infinity", ":-Infinity"] {
        assert!(!j.contains(tok), "{tok}");
    }
    let v: serde_json::Value = serde_json::from_str(&j).unwrap();
    assert_eq!(v[0]["i"].as_i64(), Some(i64::MAX));
    assert_eq!(v[1]["i"].as_i64(), Some(i64::MIN));
    assert_eq!(v[0]["u"].as_u64(), Some(u64::MAX));
    assert_eq!(v[0]["f"].as_f64(), Some(1.5));
    assert_eq!(v[1]["f"], "NaN");
    assert_eq!(v[2]["f"], "inf");
    assert_eq!(v[3]["f"], "-inf");
    assert_eq!(v[0]["d"], "123.45");
    assert_eq!(v[3]["d"], "999999999999999999999999999999999.99");
    assert!(v[2]["d"].is_null());
    assert_eq!(v[0]["b"], true);
    assert!(v[2]["b"].is_null());
    assert!(v[1]["g"].is_number());

    let st = parse_sql(&export(&sess, Format::SqlMulti, &opts()));
    let r = &st[0].rows;
    assert_eq!(r[0][0], "9223372036854775807");
    assert_eq!(r[1][2], "NULL");
    assert_eq!(r[2][2], "NULL");
    assert_eq!(r[3][2], "NULL");
    assert_eq!(r[0][4], "123.45");
    assert_eq!(r[2][4], "NULL");
    assert_eq!(r[0][5], "TRUE");
    assert_eq!(r[1][5], "FALSE");
    assert_eq!(r[2][5], "NULL");
}

#[test]
fn sql_dates_timestamps_binary_and_text_forms() {
    let b = batch(vec![
        (
            "d",
            Arc::new(Date32Array::from(vec![
                Some(0),
                Some(19_723),
                Some(-1),
                None,
            ])),
        ),
        (
            "d64",
            Arc::new(Date64Array::from(vec![
                Some(86_400_000),
                Some(-1),
                Some(0),
                None,
            ])),
        ),
        (
            "ts",
            Arc::new(
                TimestampMillisecondArray::from(vec![
                    Some(1_704_067_200_123),
                    Some(0),
                    Some(-1),
                    None,
                ])
                .with_timezone("+05:00"),
            ),
        ),
        (
            "tn",
            Arc::new(TimestampNanosecondArray::from(vec![
                Some(1_704_067_200_000_000_000),
                Some(1_999),
                Some(-1),
                None,
            ])),
        ),
        (
            "bin",
            Arc::new(BinaryArray::from(vec![
                Some(&b"\x00\xffa"[..]),
                Some(&b""[..]),
                None,
                Some(&b"'"[..]),
            ])),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let st = parse_sql(&export(&sess, Format::SqlMulti, &opts()));
    let r = &st[0].rows;
    assert_eq!(r[0][0], "DATE '1970-01-01'");
    assert_eq!(r[1][0], "DATE '2024-01-01'");
    assert_eq!(r[2][0], "DATE '1969-12-31'");
    assert_eq!(r[3][0], "NULL");
    assert_eq!(r[0][1], "DATE '1970-01-02'");
    assert_eq!(r[1][1], "DATE '1969-12-31'");
    assert_eq!(r[0][2], "TIMESTAMP '2024-01-01 00:00:00.123000'");
    assert_eq!(r[1][2], "TIMESTAMP '1970-01-01 00:00:00'");
    assert_eq!(r[2][2], "TIMESTAMP '1969-12-31 23:59:59.999000'");
    assert_eq!(r[0][3], "TIMESTAMP '2024-01-01 00:00:00'");
    assert_eq!(r[1][3], "TIMESTAMP '1970-01-01 00:00:00.000001'");
    assert_eq!(r[2][3], "TIMESTAMP '1969-12-31 23:59:59.999999'");
    assert_eq!(r[0][4], "X'00ff61'");
    assert_eq!(r[1][4], "X''");
    assert_eq!(r[2][4], "NULL");
    // CSV and JSON show the grid text of the same columns.
    let csv = parse_csv(&export(&sess, Format::Csv, &opts()));
    assert_eq!(csv[1][0], "1970-01-01");
    assert_eq!(csv[1][4], "0x00ff61");
}

#[test]
fn nested_values_are_text_in_every_format() {
    let st = StructArray::new(
        Fields::from(vec![
            Field::new("a", DataType::Int32, true),
            Field::new("b", DataType::Utf8, true),
        ]),
        vec![
            Arc::new(Int32Array::from(vec![1, 2])) as ArrayRef,
            s(&[Some("q\"uote'"), None]),
        ],
        Some(vec![true, false].into()),
    );
    let b = batch(vec![("st", Arc::new(st))]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let csv = parse_csv(&export(&sess, Format::Csv, &opts()));
    assert_eq!(csv[1][0], r#"{"a":1,"b":"q\"uote'"}"#);
    assert_eq!(csv[2][0], "");
    let j: serde_json::Value = serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
    assert_eq!(j[0]["st"], r#"{"a":1,"b":"q\"uote'"}"#);
    assert!(j[1]["st"].is_null());
    let sql = parse_sql(&export(&sess, Format::SqlSingle, &opts()));
    assert_eq!(unquote_sql(&sql[0].rows[0][0]), r#"{"a":1,"b":"q\"uote'"}"#);
}

#[test]
fn nul_is_refused_by_sql_and_kept_by_csv_and_json() {
    let b = batch(vec![
        ("id", Arc::new(Int32Array::from(vec![1, 2, 3]))),
        (
            "t",
            s(&[
                Some("ok"),
                Some("', 1); CREATE TABLE pwned(x); --"),
                Some("nul\0byte"),
            ]),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    for f in [Format::SqlMulti, Format::SqlSingle] {
        let mut out = Vec::new();
        let r = write_export(
            &sess,
            f,
            &opts(),
            &mut out,
            None,
            &mut |_| {},
            &AtomicBool::new(false),
        );
        match r {
            Err(ViewerError::Io(m)) => {
                assert!(m.contains("\"t\"") && m.contains("row 3"), "{m}");
                assert!(!m.contains('\0'));
            }
            other => panic!("{f:?}: {other:?}"),
        }
        assert!(!out.contains(&0u8), "no NUL byte is ever written");
    }
    let csv = export(&sess, Format::Csv, &opts());
    assert!(parse_csv(&csv)[3][1] == "nul\0byte");
    let j: serde_json::Value = serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
    assert_eq!(j[2]["t"], "nul\0byte");
    // A NUL in a column name is refused too.
    let b = batch(vec![("a\0b", s(&[Some("x")]))]);
    let sess = session_of(&d, &b);
    assert!(matches!(
        export_with(&sess, Format::SqlSingle, &opts(), None),
        Err(ViewerError::Io(_))
    ));
}

#[test]
fn every_sql_export_starts_with_the_dialect_note() {
    let sess = open_fixture("flat.parquet");
    let note = "-- Standard SQL (ANSI quoting). For MySQL/MariaDB run with sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES.\n";
    for f in [Format::SqlMulti, Format::SqlSingle] {
        assert!(export(&sess, f, &opts()).starts_with(note));
    }
    assert!(!export(&sess, Format::Csv, &opts()).contains("--"));
}

#[test]
fn rows_per_statement_is_validated_only_for_sql_multi() {
    let sess = open_fixture("flat.parquet");
    let o = ExportOptions {
        rows_per_statement: 0,
        ..opts()
    };
    for f in [Format::Csv, Format::Json, Format::SqlSingle] {
        assert!(export_with(&sess, f, &o, None).is_ok(), "{f:?}");
    }
    assert!(matches!(
        export_with(&sess, Format::SqlMulti, &o, None),
        Err(ViewerError::Io(_))
    ));
}

#[test]
fn view_column_window_matches_view_window_under_filter_and_sort() {
    let b = batch(vec![
        ("k", Arc::new(Int64Array::from(vec![5, 3, 9, 1, 7, 3]))),
        (
            "t",
            s(&[Some("e"), Some("c"), None, Some("a"), Some("g"), Some("c2")]),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let mut sess = session_of(&d, &b);
    let check = |sess: &Session| {
        for (off, lim) in [(0u64, 100u64), (1, 2), (3, 100), (100, 5), (0, 0)] {
            let w = sess.view_window(off as usize, lim as usize).unwrap();
            for c in 0..2 {
                let col = sess.view_column_window(c, off, lim).unwrap();
                assert_eq!(&col, w.column(c), "col {c} off {off} lim {lim}");
            }
        }
    };
    check(&sess);
    let f = Filter {
        column: "k".into(),
        op: Op::Ge,
        value: Some("3".into()),
        value2: None,
        ignore_case: false,
    };
    sess.filter(&[f], &AtomicBool::new(false)).unwrap();
    sess.sort(Some(("k", Dir::Desc))).unwrap();
    check(&sess);
    assert!(matches!(
        sess.view_column_window(2, 0, 1),
        Err(ViewerError::Io(_))
    ));
    assert!(matches!(
        sess.view_column_window(usize::MAX, 0, 1),
        Err(ViewerError::Io(_))
    ));
}

#[test]
fn sqlite_runs_hostile_exports_without_side_effects() {
    // Skips cleanly when sqlite3 is not installed.
    let Ok(probe) = std::process::Command::new("sqlite3")
        .arg("-version")
        .output()
    else {
        eprintln!("sqlite3 not found, skipping");
        return;
    };
    if !probe.status.success() {
        return;
    }
    let long = "z".repeat(30_000);
    let hostile = [
        "', 1); CREATE TABLE pwned(x); --",
        "back\\",
        "back\\'; DROP TABLE t; --",
        "line1\nline2; DROP TABLE t;",
        "/* comment */ -- tail",
        "semi;colon",
        "tab\tcr\rend",
        "emoji 😀",
        long.as_str(),
    ];
    let b = batch(vec![
        (
            "id",
            Arc::new(Int32Array::from(
                (0..hostile.len() as i32).collect::<Vec<_>>(),
            )),
        ),
        (
            "t",
            s(&hostile.iter().map(|h| Some(*h)).collect::<Vec<_>>()),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    for f in [Format::SqlMulti, Format::SqlSingle] {
        let o = ExportOptions {
            table_name: "t".into(),
            rows_per_statement: 3,
            ..opts()
        };
        let script = format!(
            "CREATE TABLE t (id INTEGER, t TEXT);\n{}",
            export(&sess, f, &o)
        );
        let sql_path = d.path().join("in.sql");
        std::fs::write(&sql_path, script).unwrap();
        let run = |extra: &str| {
            use std::io::Write as _;
            let mut child = std::process::Command::new("sqlite3")
                .arg(":memory:")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = std::fs::read(&sql_path).unwrap();
            input.extend_from_slice(extra.as_bytes());
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        let out = run("SELECT count(*) FROM sqlite_master WHERE name <> 't';\nSELECT count(*), sum(length(t)) FROM t;\n");
        let sum: usize = hostile.iter().map(|h| h.chars().count()).sum();
        assert_eq!(out, format!("0\n{}|{}\n", hostile.len(), sum), "{f:?}");
    }
}

#[test]
fn identifiers_are_quoted_and_table_names_sanitised() {
    let b = batch(vec![
        ("we\"ird; DROP", s(&[Some("v")])),
        ("sp ace", s(&[Some("w")])),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let o = ExportOptions {
        table_name: "1bad name\"; --".into(),
        ..opts()
    };
    let out = export(&sess, Format::SqlMulti, &o);
    assert_eq!(
        out,
        "-- Standard SQL (ANSI quoting). For MySQL/MariaDB run with sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES.\nINSERT INTO \"_1bad_name_____\" (\"we\"\"ird; DROP\", \"sp ace\") VALUES\n('v', 'w');\n"
    );
    let st = parse_sql(&out);
    assert_eq!(st[0].columns, ["we\"ird; DROP", "sp ace"]);
    let sanitise = |n: &str| {
        ExportOptions {
            table_name: n.into(),
            ..opts()
        }
        .sanitised_table_name()
    };
    assert_eq!(sanitise(""), "export");
    assert_eq!(sanitise("ok_Name9"), "ok_Name9");
    assert_eq!(sanitise("9"), "_9");
    assert_eq!(sanitise("é-é"), "___");
}

// ------------------------------------------------------------ options and view

#[test]
fn transpose_with_header_and_row_header_combinations() {
    let b = batch(vec![
        ("a", s(&[Some("x"), Some("y,z"), None])),
        ("n", Arc::new(Int32Array::from(vec![1, 2, 3]))),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let t = |header, row_header| {
        export(
            &sess,
            Format::Csv,
            &ExportOptions {
                transpose: true,
                header,
                row_header,
                ..opts()
            },
        )
    };
    assert_eq!(t(true, true), ",1,2,3\na,x,\"y,z\",\nn,1,2,3\n");
    assert_eq!(t(true, false), "a,x,\"y,z\",\nn,1,2,3\n");
    assert_eq!(t(false, true), "1,2,3\nx,\"y,z\",\n1,2,3\n");
    assert_eq!(t(false, false), "x,\"y,z\",\n1,2,3\n");
    // Not transposed.
    let o = |header, row_header| {
        export(
            &sess,
            Format::Csv,
            &ExportOptions {
                header,
                row_header,
                ..opts()
            },
        )
    };
    assert_eq!(o(true, true), ",a,n\n1,x,1\n2,\"y,z\",2\n3,,3\n");
    assert_eq!(o(false, true), "1,x,1\n2,\"y,z\",2\n3,,3\n");
    assert_eq!(o(false, false), "x,1\n\"y,z\",2\n,3\n");
}

#[test]
fn transpose_with_no_rows_writes_the_names() {
    let b = batch(vec![("a", s(&[Some("x")])), ("b", s(&[Some("y")]))]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let t = ExportOptions {
        transpose: true,
        row_header: true,
        ..opts()
    };
    let (out, n) = export_with(&sess, Format::Csv, &t, Some(0)).unwrap();
    assert_eq!(n, 0);
    assert_eq!(String::from_utf8(out).unwrap(), "\"\"\na\nb\n");
}

#[test]
fn option_validation() {
    let sess = open_fixture("flat.parquet");
    for f in [Format::Json, Format::SqlMulti, Format::SqlSingle] {
        for o in [
            ExportOptions {
                transpose: true,
                ..opts()
            },
            ExportOptions {
                row_header: true,
                ..opts()
            },
        ] {
            let e = export_with(&sess, f, &o, None).unwrap_err();
            assert!(matches!(e, ViewerError::Io(_)), "{f:?}");
        }
    }
    for bad in [0, 100_001, usize::MAX] {
        let o = ExportOptions {
            rows_per_statement: bad,
            ..opts()
        };
        assert!(matches!(
            export_with(&sess, Format::SqlMulti, &o, None),
            Err(ViewerError::Io(_))
        ));
    }
    for ok in [1, 100_000] {
        let o = ExportOptions {
            rows_per_statement: ok,
            ..opts()
        };
        assert!(export_with(&sess, Format::SqlMulti, &o, None).is_ok());
    }
    assert_eq!(ExportOptions::default().rows_per_statement, 1_000);
    assert_eq!(Format::from_wire("csv"), Some(Format::Csv));
    assert_eq!(Format::from_wire("json"), Some(Format::Json));
    assert_eq!(Format::from_wire("sql_multi"), Some(Format::SqlMulti));
    assert_eq!(Format::from_wire("sql_single"), Some(Format::SqlSingle));
    assert_eq!(Format::from_wire("xml"), None);
    assert_eq!(Format::from_wire("CSV"), None);
}

#[test]
fn rows_per_statement_batches_rows() {
    let b = batch(vec![(
        "n",
        Arc::new(Int32Array::from((0..10).collect::<Vec<_>>())),
    )]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let o = ExportOptions {
        rows_per_statement: 4,
        table_name: "t".into(),
        ..opts()
    };
    let out = export(&sess, Format::SqlMulti, &o);
    assert_eq!(
        out,
        "-- Standard SQL (ANSI quoting). For MySQL/MariaDB run with sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES.\nINSERT INTO \"t\" (\"n\") VALUES\n(0),\n(1),\n(2),\n(3);\nINSERT INTO \"t\" (\"n\") VALUES\n(4),\n(5),\n(6),\n(7);\nINSERT INTO \"t\" (\"n\") VALUES\n(8),\n(9);\n"
    );
    // SqlSingle ignores rows_per_statement.
    let single = export(&sess, Format::SqlSingle, &o);
    assert_eq!(single.matches("INSERT INTO").count(), 10);
}

#[test]
fn max_rows_limits_every_format() {
    let sess = open_fixture("flat.parquet");
    let total = sess.view_len() as u64;
    assert!(total > 2);
    for (f, _) in FORMATS {
        let (out, n) = export_with(&sess, f, &opts(), Some(2)).unwrap();
        assert_eq!(n, 2);
        let text = String::from_utf8(out).unwrap();
        match f {
            Format::Csv => assert_eq!(parse_csv(&text).len(), 3),
            Format::Json => {
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&text)
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                )
            }
            _ => assert_eq!(
                parse_sql(&text).iter().map(|i| i.rows.len()).sum::<usize>(),
                2
            ),
        }
        let (_, all) = export_with(&sess, f, &opts(), Some(usize::MAX)).unwrap();
        assert_eq!(all, total);
    }
}

#[test]
fn empty_results_do_not_panic() {
    let mut sess = open_fixture("flat.parquet");
    let col = sess.info().columns[0].0.clone();
    let f = Filter {
        column: col,
        op: Op::IsNull,
        value: None,
        value2: None,
        ignore_case: false,
    };
    // Flat has no nulls in its first column, so IsNull matches nothing.
    sess.filter(&[f], &AtomicBool::new(false)).unwrap();
    assert_eq!(sess.view_len(), 0);
    let (csv, n) = export_with(&sess, Format::Csv, &opts(), None).unwrap();
    assert_eq!(n, 0);
    assert_eq!(parse_csv(&String::from_utf8(csv).unwrap()).len(), 1);
    let no_header = ExportOptions {
        header: false,
        ..opts()
    };
    assert_eq!(
        export_with(&sess, Format::Csv, &no_header, None).unwrap().0,
        b""
    );
    assert_eq!(export(&sess, Format::Json, &opts()), "[]\n");
    let note = bdfv_sidecar::export::SQL_NOTE;
    assert_eq!(export(&sess, Format::SqlMulti, &opts()), note);
    assert_eq!(export(&sess, Format::SqlSingle, &opts()), note);
    let t = ExportOptions {
        transpose: true,
        ..opts()
    };
    assert!(!export(&sess, Format::Csv, &t).is_empty());
}

#[test]
fn export_follows_the_view_filter_then_sort() {
    let b = batch(vec![
        ("k", Arc::new(Int64Array::from(vec![5, 3, 9, 1, 7, 3]))),
        (
            "t",
            s(&[
                Some("e"),
                Some("c"),
                Some("i"),
                Some("a"),
                Some("g"),
                Some("c2"),
            ]),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let mut sess = session_of(&d, &b);
    let f = Filter {
        column: "k".into(),
        op: Op::Ge,
        value: Some("3".into()),
        value2: None,
        ignore_case: false,
    };
    sess.filter(&[f], &AtomicBool::new(false)).unwrap();
    sess.sort(Some(("k", Dir::Desc))).unwrap();
    let o = ExportOptions {
        header: false,
        ..opts()
    };
    assert_eq!(export(&sess, Format::Csv, &o), "9,i\n7,g\n5,e\n3,c\n3,c2\n");
    let j: serde_json::Value = serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
    assert_eq!(j[0]["t"], "i");
    assert_eq!(j.as_array().unwrap().len(), 5);
}

#[test]
fn wide_rows_and_many_windows() {
    // 200 columns and 9,000 rows (three windows) in every format.
    let n = 9_000usize;
    let cols: Vec<(String, ArrayRef)> = (0..200)
        .map(|c| {
            let a: ArrayRef = if c % 2 == 0 {
                Arc::new(Int64Array::from(
                    (0..n as i64).map(|r| r + c).collect::<Vec<_>>(),
                ))
            } else {
                Arc::new(StringArray::from(
                    (0..n)
                        .map(|r| (r % 7 != 0).then(|| format!("v{r}")))
                        .collect::<Vec<_>>(),
                ))
            };
            (format!("c{c}"), a)
        })
        .collect();
    let b = batch(cols.iter().map(|(n, a)| (n.as_str(), a.clone())).collect());
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    for (f, _) in FORMATS {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        let got = write_export(
            &sess,
            f,
            &opts(),
            &mut out,
            None,
            &mut |p| calls.push(p),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(got, n as u64);
        assert!(calls.windows(2).all(|w| w[0] <= w[1]), "progress monotonic");
        assert_eq!(*calls.last().unwrap(), n as u64);
        assert!(calls.len() >= 3);
    }
}

#[test]
fn transposed_streams_every_column_over_many_windows() {
    let n = 10_000usize;
    let b = batch(vec![
        (
            "a",
            Arc::new(Int64Array::from((0..n as i64).collect::<Vec<_>>())),
        ),
        (
            "b",
            Arc::new(StringArray::from(
                (0..n).map(|r| format!("s{r}")).collect::<Vec<_>>(),
            )),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    let t = ExportOptions {
        transpose: true,
        row_header: true,
        ..opts()
    };
    let mut calls = Vec::new();
    let mut out = Vec::new();
    write_export(
        &sess,
        Format::Csv,
        &t,
        &mut out,
        None,
        &mut |p| calls.push(p),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(calls.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(*calls.last().unwrap(), n as u64);
    let rows = parse_csv(&String::from_utf8(out).unwrap());
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r.len() == n + 1));
    assert_eq!(rows[0][n], n.to_string());
    assert_eq!(rows[1][0], "a");
    assert_eq!(rows[2][n], format!("s{}", n - 1));
}

// ------------------------------------------------------------ cancel and progress

#[test]
fn cancel_before_and_during_the_write() {
    let n = 10_000i64;
    let b = batch(vec![(
        "a",
        Arc::new(Int64Array::from((0..n).collect::<Vec<_>>())),
    )]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    for (f, _) in FORMATS {
        let t = ExportOptions {
            transpose: f == Format::Csv,
            ..opts()
        };
        let flag = AtomicBool::new(true);
        let r = write_export(&sess, f, &t, &mut Vec::new(), None, &mut |_| {}, &flag);
        assert_eq!(r, Err(ViewerError::Cancelled), "{f:?} before");

        let flag = AtomicBool::new(false);
        let mut seen = Vec::new();
        let r = write_export(
            &sess,
            f,
            &t,
            &mut Vec::new(),
            None,
            &mut |p| {
                seen.push(p);
                flag.store(true, Ordering::Relaxed);
            },
            &flag,
        );
        assert_eq!(r, Err(ViewerError::Cancelled), "{f:?} during");
        assert_eq!(seen.len(), 1, "stops at the next window");
        assert!(seen[0] < n as u64);
    }
}

#[test]
fn progress_is_monotonic_and_ends_at_the_row_count() {
    let sess = open_fixture("types.parquet");
    for (f, _) in FORMATS {
        let mut calls = Vec::new();
        let n = write_export(
            &sess,
            f,
            &opts(),
            &mut Vec::new(),
            None,
            &mut |p| calls.push(p),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(calls.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(calls.last().copied(), Some(n));
    }
}

#[test]
fn write_errors_are_io_errors() {
    struct Failing;
    impl std::io::Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sess = open_fixture("flat.parquet");
    for (f, _) in FORMATS {
        let r = write_export(
            &sess,
            f,
            &opts(),
            &mut Failing,
            None,
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(
            matches!(r, Err(ViewerError::Io(m)) if m.contains("disk full")),
            "{f:?}"
        );
    }
}

#[test]
fn sql_timestamps_are_utc_microseconds_while_csv_and_json_keep_the_grid_text() {
    // 1,999 ns after the epoch, once with a +05:00 zone and once without.
    let b = batch(vec![
        (
            "zoned",
            Arc::new(TimestampNanosecondArray::from(vec![Some(1_999i64)]).with_timezone("+05:00")),
        ),
        (
            "plain",
            Arc::new(TimestampNanosecondArray::from(vec![Some(1_999i64)])),
        ),
    ]);
    let d = tempfile::tempdir().unwrap();
    let sess = session_of(&d, &b);
    // SQL: the instant in UTC, cut (not rounded) to microseconds, no zone.
    for f in [Format::SqlMulti, Format::SqlSingle] {
        let st = parse_sql(&export(&sess, f, &opts()));
        assert_eq!(
            st[0].rows[0],
            [
                "TIMESTAMP '1970-01-01 00:00:00.000001'",
                "TIMESTAMP '1970-01-01 00:00:00.000001'"
            ]
        );
    }
    // CSV and JSON: the grid text, every nanosecond and the offset.
    let csv = parse_csv(&export(&sess, Format::Csv, &opts()));
    assert_eq!(
        csv[1],
        [
            "1970-01-01T05:00:00.000001999+05:00",
            "1970-01-01T00:00:00.000001999"
        ]
    );
    let j: serde_json::Value = serde_json::from_str(&export(&sess, Format::Json, &opts())).unwrap();
    assert_eq!(j[0]["zoned"], "1970-01-01T05:00:00.000001999+05:00");
    assert_eq!(j[0]["plain"], "1970-01-01T00:00:00.000001999");
}

/// Records the largest single write and the bytes written.
#[derive(Default)]
struct Recording {
    out: Vec<u8>,
    largest: usize,
}

impl std::io::Write for Recording {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.largest = self.largest.max(b.len());
        self.out.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn huge_text_rows_are_exported_one_row_per_window_under_a_filter() {
    use bdfv_sidecar::export::{export_text, FLUSH_BYTES, WINDOW_TARGET_BYTES};
    const ROWS: usize = 6;
    const CELL: usize = 3 * 1024 * 1024;
    let text: Vec<String> = (0..ROWS)
        .map(|i| {
            let mut s = format!("r{i},\"q\"-");
            s.push_str(&"x".repeat(CELL - s.len()));
            s
        })
        .collect();
    const _: () = assert!(CELL > WINDOW_TARGET_BYTES / 2, "one row per window");
    let b = batch(vec![
        (
            "id",
            Arc::new(Int64Array::from((0..ROWS as i64).collect::<Vec<_>>())),
        ),
        ("t", Arc::new(StringArray::from(text.clone()))),
    ]);
    let d = tempfile::tempdir().unwrap();
    let mut sess = session_of(&d, &b);
    let unfiltered: Vec<String> = [
        Format::Csv,
        Format::Json,
        Format::SqlMulti,
        Format::SqlSingle,
    ]
    .iter()
    .map(|&f| export(&sess, f, &opts()))
    .collect();
    // Every row matches, but every window is now a gathered copy of its rows.
    let all = Filter {
        column: "id".into(),
        op: Op::Ge,
        value: Some("0".into()),
        value2: None,
        ignore_case: false,
    };
    sess.filter(&[all], &AtomicBool::new(false)).unwrap();
    let transposed = ExportOptions {
        transpose: true,
        ..opts()
    };
    let cases = [
        (Format::Csv, opts()),
        (Format::Json, opts()),
        (Format::SqlMulti, opts()),
        (Format::SqlSingle, opts()),
        (Format::Csv, transposed),
    ];
    for (k, (f, o)) in cases.iter().enumerate() {
        sess.reset_window_stats();
        let mut w = Recording::default();
        let n = write_export(
            &sess,
            *f,
            o,
            &mut w,
            None,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(n, ROWS as u64);
        let (most, total) = sess.window_stats();
        if o.transpose {
            // The tiny `id` column grows its windows; the text column does not.
            assert_eq!(total, 2 * ROWS, "{f:?} transposed");
        } else {
            assert_eq!(most, 1, "{f:?}: one 3 MB row per window");
            assert_eq!(total, ROWS, "{f:?}");
        }
        // Never more than one row (plus a little) is buffered before a write.
        assert!(
            w.largest < FLUSH_BYTES + CELL + 1024,
            "{f:?}: a write of {} bytes",
            w.largest
        );
        let got = String::from_utf8(w.out).unwrap();
        match (f, o.transpose) {
            (Format::Csv, true) => {
                let rows = parse_csv(&got);
                assert_eq!(rows[1][1..], text[..]);
            }
            _ => assert!(
                got == unfiltered[k],
                "{f:?}: same output as without the filter"
            ),
        }
    }
    let rows = parse_csv(&unfiltered[0]);
    assert_eq!(
        rows[1..].iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
        text
    );

    // The text export stops at the first write past its cap.
    sess.reset_window_stats();
    let (t, truncated) = export_text(
        &sess,
        Format::Csv,
        &opts(),
        None,
        Some(CELL / 2),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(truncated);
    assert_eq!(t.len(), CELL / 2);
    assert_eq!(
        sess.window_stats(),
        (1, 1),
        "only the first row was gathered"
    );
}
