//! Helpers shared by the export tests (included with `#[path]`).
#![allow(dead_code)]

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::datatypes::{DataType, Field, Schema};
use bdfv_sidecar::export::{write_export, ExportOptions, Format};
use bdfv_sidecar::render::render_for_filter;
use bdfv_sidecar::session::Session;
use parquet::arrow::ArrowWriter;

pub fn batch(cols: Vec<(&str, ArrayRef)>) -> RecordBatch {
    let fields: Vec<Field> = cols
        .iter()
        .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
        .collect();
    RecordBatch::try_new(
        Arc::new(Schema::new(fields)),
        cols.into_iter().map(|(_, a)| a).collect(),
    )
    .unwrap()
}

/// Opens a session over `b`, written to a parquet file in `dir`.
pub fn session_of(dir: &tempfile::TempDir, b: &RecordBatch) -> Session {
    let path: PathBuf = dir.path().join("t.parquet");
    let mut w = ArrowWriter::try_new(File::create(&path).unwrap(), b.schema(), None).unwrap();
    w.write(b).unwrap();
    w.close().unwrap();
    Session::open(&path, 10_000_000, &AtomicBool::new(false)).unwrap()
}

pub fn export_with(
    s: &Session,
    f: Format,
    o: &ExportOptions,
    max_rows: Option<usize>,
) -> Result<(Vec<u8>, u64), bdfv_sidecar::error::ViewerError> {
    let mut out = Vec::new();
    let n = write_export(
        s,
        f,
        o,
        &mut out,
        max_rows,
        &mut |_| {},
        &AtomicBool::new(false),
    )?;
    Ok((out, n))
}

pub fn export(s: &Session, f: Format, o: &ExportOptions) -> String {
    String::from_utf8(export_with(s, f, o, None).unwrap().0).unwrap()
}

/// Text of every view cell (full values, no cut); `None` is null.
pub fn view_text(s: &Session) -> Vec<Vec<Option<String>>> {
    let b = s.view_window(0, s.view_len()).unwrap();
    let t = render_for_filter(&b);
    (0..t.num_rows())
        .map(|r| {
            (0..t.num_columns())
                .map(|c| {
                    let a = t.column(c).as_string::<i32>();
                    (!a.is_null(r)).then(|| a.value(r).to_string())
                })
                .collect()
        })
        .collect()
}

pub fn is_text_type(dt: &DataType) -> bool {
    matches!(dt, DataType::Utf8 | DataType::LargeUtf8)
}

/// A small RFC 4180 reader: records of fields. Panics on malformed input.
pub fn parse_csv(s: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = s.chars().peekable();
    let mut in_quotes = false;
    let mut at_start = true;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if at_start => in_quotes = true,
            '"' => panic!("quote inside an unquoted field"),
            ',' => {
                row.push(std::mem::take(&mut field));
                at_start = true;
                continue;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_start = true;
                continue;
            }
            c => field.push(c),
        }
        at_start = false;
    }
    assert!(!in_quotes, "unterminated quote");
    assert!(field.is_empty() && row.is_empty(), "missing final newline");
    rows
}

/// One parsed `INSERT`: columns and rows of raw SQL value text.
pub struct Insert {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Strict tokeniser for the writer's SQL: panics on anything unexpected.
pub fn parse_sql(s: &str) -> Vec<Insert> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    fn lit(c: &[char], i: &mut usize, q: char) -> String {
        assert_eq!(c[*i], q);
        *i += 1;
        let mut s = String::new();
        loop {
            assert!(*i < c.len(), "unterminated {q} literal");
            if c[*i] == q {
                if c.get(*i + 1) == Some(&q) {
                    s.push(q);
                    *i += 2;
                } else {
                    *i += 1;
                    return s;
                }
            } else {
                s.push(c[*i]);
                *i += 1;
            }
        }
    }
    fn expect(c: &[char], i: &mut usize, t: &str) {
        for ch in t.chars() {
            assert_eq!(c.get(*i), Some(&ch), "expected {t:?} at {}", *i);
            *i += 1;
        }
    }
    // Every export starts with the dialect note comment line.
    expect(&c, &mut i, bdfv_sidecar::export::SQL_NOTE);
    while i < c.len() {
        expect(&c, &mut i, "INSERT INTO ");
        let table = lit(&c, &mut i, '"');
        expect(&c, &mut i, " (");
        let mut columns = vec![lit(&c, &mut i, '"')];
        while c[i] == ',' {
            expect(&c, &mut i, ", ");
            columns.push(lit(&c, &mut i, '"'));
        }
        expect(&c, &mut i, ") VALUES\n");
        let mut rows = Vec::new();
        loop {
            expect(&c, &mut i, "(");
            let mut vals = Vec::new();
            loop {
                // One value: raw text up to a top-level `,` or `)`.
                let mut v = String::new();
                loop {
                    match c[i] {
                        '\'' => {
                            v.push('\'');
                            v.push_str(&lit(&c, &mut i, '\'').replace('\'', "''"));
                            v.push('\'');
                        }
                        ',' | ')' => break,
                        '(' | ';' | '\n' | '"' => panic!("unexpected {:?} in a value", c[i]),
                        ch => {
                            v.push(ch);
                            i += 1;
                        }
                    }
                }
                vals.push(v);
                if c[i] == ',' {
                    expect(&c, &mut i, ", ");
                } else {
                    break;
                }
            }
            expect(&c, &mut i, ")");
            assert_eq!(vals.len(), columns.len(), "value count per row");
            rows.push(vals);
            match c[i] {
                ',' => expect(&c, &mut i, ",\n"),
                ';' => {
                    expect(&c, &mut i, ";\n");
                    break;
                }
                x => panic!("bad row end {x:?}"),
            }
        }
        out.push(Insert {
            table,
            columns,
            rows,
        });
    }
    out
}

/// Decodes a SQL string literal (`'a''b'`) written by the exporter.
pub fn unquote_sql(v: &str) -> String {
    let inner = v
        .strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .unwrap();
    inner.replace("''", "'")
}
