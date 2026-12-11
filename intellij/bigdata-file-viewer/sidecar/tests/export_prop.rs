//! Property tests: random batches written as CSV and JSON parse back equal.
//! `PROPTEST_CASES` raises the case count (default 24 here: each case writes a file).

mod export_common;

use std::sync::Arc;

use arrow::array::{ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray};
use bdfv_sidecar::export::{ExportOptions, Format};
use export_common::*;
use proptest::prelude::*;

fn text() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        1 => Just(None),
        6 => proptest::collection::vec(
            prop_oneof![
                3 => proptest::char::range('a', 'z'),
                1 => Just('"'),
                1 => Just('\''),
                1 => Just('\n'),
                1 => Just('\r'),
                1 => Just(','),
                1 => Just('\\'),
                1 => Just('\0'),
                1 => Just('='),
                1 => Just('-'),
                1 => Just('😀'),
                1 => Just('é'),
            ],
            0..12
        ).prop_map(|c| Some(c.into_iter().collect::<String>())),
    ]
}

fn float() -> impl Strategy<Value = Option<f64>> {
    prop_oneof![
        1 => Just(None),
        1 => Just(Some(f64::NAN)),
        1 => Just(Some(f64::INFINITY)),
        1 => Just(Some(f64::NEG_INFINITY)),
        6 => any::<f64>().prop_map(Some),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn csv_and_json_round_trip(
        rows in proptest::collection::vec((text(), proptest::option::of(any::<i64>()), float(), proptest::option::of(any::<bool>())), 1..60),
    ) {
        let t: Vec<Option<String>> = rows.iter().map(|r| r.0.clone()).collect();
        let i: Vec<Option<i64>> = rows.iter().map(|r| r.1).collect();
        let f: Vec<Option<f64>> = rows.iter().map(|r| r.2).collect();
        let b: Vec<Option<bool>> = rows.iter().map(|r| r.3).collect();
        let cols: Vec<(&str, ArrayRef)> = vec![
            ("t", Arc::new(StringArray::from(t.clone()))),
            ("i", Arc::new(Int64Array::from(i.clone()))),
            ("f", Arc::new(Float64Array::from(f.clone()))),
            ("b", Arc::new(BooleanArray::from(b.clone()))),
        ];
        let d = tempfile::tempdir().unwrap();
        let sess = session_of(&d, &batch(cols));

        // CSV (no neutralisation): fields equal the typed values' text.
        let o = ExportOptions { neutralise_formulas: false, ..ExportOptions::default() };
        let csv = parse_csv(&export(&sess, Format::Csv, &o));
        prop_assert_eq!(csv.len(), rows.len() + 1);
        for (r, row) in rows.iter().enumerate() {
            let got = &csv[r + 1];
            prop_assert_eq!(&got[0], &row.0.clone().unwrap_or_default());
            prop_assert_eq!(&got[1], &row.1.map(|v| v.to_string()).unwrap_or_default());
            match row.2 {
                Some(x) if x.is_finite() => prop_assert_eq!(got[2].parse::<f64>().unwrap(), x),
                Some(x) if x.is_nan() => prop_assert_eq!(got[2].as_str(), "NaN"),
                Some(x) => prop_assert_eq!(got[2].as_str(), if x > 0.0 { "inf" } else { "-inf" }),
                None => prop_assert_eq!(got[2].as_str(), ""),
            }
            prop_assert_eq!(&got[3], &row.3.map(|v| v.to_string()).unwrap_or_default());
        }

        // JSON.
        let json_text = export(&sess, Format::Json, &ExportOptions::default());
        let j: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        for (r, row) in rows.iter().enumerate() {
            let o = &j[r];
            match &row.0 {
                Some(s) => prop_assert_eq!(o["t"].as_str().unwrap(), s.as_str()),
                None => prop_assert!(o["t"].is_null()),
            }
            prop_assert_eq!(o["i"].as_i64(), row.1);
            match row.2 {
                // serde_json (without `float_roundtrip`) parses within a couple of ulps, so
                // check the emitted text exactly and the parsed value by ulp distance (a relative
                // tolerance cannot hold for subnormals, whose ulp is large relative to the value).
                Some(x) if x.is_finite() => {
                    let needle = format!("\"f\":{x:?}");
                    prop_assert!(json_text.contains(&needle));
                    let y = o["f"].as_f64().unwrap();
                    prop_assert_eq!(y.is_sign_negative(), x.is_sign_negative());
                    let ulps = y.to_bits().abs_diff(x.to_bits());
                    prop_assert!(ulps <= 2, "{} parsed as {} ({} ulps)", x, y, ulps);
                }
                Some(x) if x.is_nan() => prop_assert_eq!(o["f"].as_str().unwrap(), "NaN"),
                Some(x) => prop_assert_eq!(o["f"].as_str().unwrap(), if x > 0.0 { "inf" } else { "-inf" }),
                None => prop_assert!(o["f"].is_null()),
            }
            prop_assert_eq!(o["b"].as_bool(), row.3);
        }

        // SQL: a NUL anywhere is refused; otherwise tokenise strictly and decode strings.
        let sql_opts = ExportOptions { rows_per_statement: 7, ..ExportOptions::default() };
        if rows.iter().any(|r| r.0.as_ref().is_some_and(|s| s.contains('\0'))) {
            prop_assert!(export_with(&sess, Format::SqlMulti, &sql_opts, None).is_err());
            return Ok(());
        }
        let st = parse_sql(&export(&sess, Format::SqlMulti, &sql_opts));
        let all: Vec<&Vec<String>> = st.iter().flat_map(|s| &s.rows).collect();
        prop_assert_eq!(all.len(), rows.len());
        for (r, row) in rows.iter().enumerate() {
            match &row.0 {
                Some(s) => prop_assert_eq!(unquote_sql(&all[r][0]), s.clone()),
                None => prop_assert_eq!(all[r][0].as_str(), "NULL"),
            }
        }
    }
}
