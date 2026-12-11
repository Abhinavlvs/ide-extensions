//! Export writers: CSV, JSON and SQL `INSERT` text for the current view of a
//! [`Session`] (filter, then sort).
//!
//! The writers read typed, full-fidelity rows through [`Session::view_window`]
//! in windows sized from the bytes per row (see [`WINDOW_TARGET_BYTES`]), of
//! at most [`WINDOW_ROWS`] rows, and hand the output to the writer in pieces of
//! about [`FLUSH_BYTES`]. With a filter or sort active a window is a copy of its
//! rows, so a file of huge cells is exported a few rows at a time and the extra
//! memory stays a few MiB plus one row, whatever the view. They never use the display
//! renderer (`render_for_display`, which cuts cells at 10,000 chars and adds an
//! ellipsis). Scalars that have no typed text of their own (numbers, decimals,
//! nested values, ...) get their text from `render_for_filter`, which cuts
//! nothing.
//!
//! # SQL dialect
//!
//! The SQL output is standard SQL: identifiers are double-quoted with `"`
//! doubled, string literals are single-quoted with `'` doubled, and nothing
//! else is escaped. In particular a backslash is an ordinary character, as in
//! standard SQL and PostgreSQL (with `standard_conforming_strings`, the
//! default). MySQL and MariaDB treat a backslash as an escape character unless
//! `NO_BACKSLASH_ESCAPES` is set, so a script holding backslashes must be run
//! there with that mode on. Every SQL export therefore starts with the comment
//! line [`SQL_NOTE`] saying so.
//!
//! A text cell or column name holding a NUL character is refused with a typed
//! `Io` error naming the column and row: SQL clients cut a line at the NUL, which
//! leaves the literal open and runs the following text as SQL. CSV and JSON
//! write such text normally (JSON escapes it).
//!
//! Dates and timestamps are typed literals (`DATE '...'`, `TIMESTAMP '...'`),
//! which SQLite and SQL Server do not accept. A timestamp is written as the
//! instant in UTC, cut to microseconds, without a zone: nanoseconds are lost
//! and so is the original offset. CSV and JSON write the grid text instead,
//! which keeps every nanosecond and the offset.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, RecordBatch, StringArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray,
};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};

use crate::error::ViewerError;
use crate::render::{render_for_filter, write_json_str};
use crate::session::Session;

/// Most rows read from the view at once.
pub const WINDOW_ROWS: usize = 4_096;

/// Output bytes one window aims for (4 MiB). The first window is one row; each
/// next one is sized from the output bytes per row just measured, growing at
/// most 8x per window, capped at [`WINDOW_ROWS`] and never below one row.
pub const WINDOW_TARGET_BYTES: usize = 4 * 1024 * 1024;

/// Output text is written to the writer once it holds this much (1 MiB), at a
/// row (or, transposed, a cell) boundary.
pub const FLUSH_BYTES: usize = 1024 * 1024;

/// Largest `rows_per_statement`.
pub const MAX_ROWS_PER_STATEMENT: usize = 100_000;

/// Output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// RFC 4180 CSV.
    Csv,
    /// A JSON array of objects.
    Json,
    /// `INSERT` statements with many rows each.
    SqlMulti,
    /// One `INSERT` statement per row.
    SqlSingle,
}

impl Format {
    /// Parses the wire name: `csv`, `json`, `sql_multi` or `sql_single`.
    pub fn from_wire(s: &str) -> Option<Format> {
        match s {
            "csv" => Some(Format::Csv),
            "json" => Some(Format::Json),
            "sql_multi" => Some(Format::SqlMulti),
            "sql_single" => Some(Format::SqlSingle),
            _ => None,
        }
    }
}

/// Export options. See [`ExportOptions::validate`] for the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    /// CSV: write the column names (a first column of names when transposed).
    pub header: bool,
    /// CSV: write the row numbers (1-based), a first column, or a first line when transposed.
    pub row_header: bool,
    /// CSV: one output line per column.
    pub transpose: bool,
    /// CSV: prefix text cells that start with `=`, `+`, `-`, `@`, tab or CR with `'`.
    pub neutralise_formulas: bool,
    /// SQL: table name, sanitised by [`ExportOptions::sanitised_table_name`].
    pub table_name: String,
    /// SQL multi-row: rows per `INSERT` statement, 1 to 100,000.
    pub rows_per_statement: usize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            header: true,
            row_header: false,
            transpose: false,
            neutralise_formulas: true,
            table_name: "export".to_string(),
            rows_per_statement: 1_000,
        }
    }
}

impl ExportOptions {
    /// `Io` error (a malformed request) when `transpose` or `row_header` is set
    /// for a format other than CSV, or `rows_per_statement` is outside 1..=100,000.
    pub fn validate(&self, format: Format) -> Result<(), ViewerError> {
        if format != Format::Csv && (self.transpose || self.row_header) {
            return Err(ViewerError::Io(
                "transpose and row_header are only valid for csv".into(),
            ));
        }
        if format == Format::SqlMulti
            && !(1..=MAX_ROWS_PER_STATEMENT).contains(&self.rows_per_statement)
        {
            return Err(ViewerError::Io(format!(
                "rows_per_statement must be between 1 and {MAX_ROWS_PER_STATEMENT}"
            )));
        }
        Ok(())
    }

    /// The table name restricted to `[A-Za-z0-9_]`: other chars become `_`, an
    /// empty name becomes `export` and a leading digit gets a `_` prefix.
    pub fn sanitised_table_name(&self) -> String {
        let mut s: String = self
            .table_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if s.is_empty() {
            s.push_str("export");
        }
        if s.starts_with(|c: char| c.is_ascii_digit()) {
            s.insert(0, '_');
        }
        s
    }
}

fn io_err(e: std::io::Error) -> ViewerError {
    ViewerError::Io(format!("write failed: {e}"))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ViewerError> {
    if cancel.load(Ordering::Relaxed) {
        Err(ViewerError::Cancelled)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- cells

/// One cell, borrowed from a [`Col`].
enum Cell<'a> {
    Null,
    Bool(bool),
    /// Integer text.
    Int(&'a str),
    /// Float text (may be `NaN`, `inf`, `-inf`).
    Float(&'a str),
    /// Decimal text.
    Dec(&'a str),
    Text(&'a str),
    Bytes(&'a [u8]),
    /// Days since 1970-01-01.
    Date(i64),
    /// Microseconds since the epoch, UTC.
    Ts(i128),
}

enum Ts {
    S(TimestampSecondArray),
    Ms(TimestampMillisecondArray),
    Us(TimestampMicrosecondArray),
    Ns(TimestampNanosecondArray),
}

enum Col {
    Bool(BooleanArray),
    Str(ArrayRef),
    Bytes(ArrayRef),
    Date32(ArrayRef),
    Date64(ArrayRef),
    Ts(Ts),
    /// Text from `render_for_filter` with the cell class.
    Rendered(StringArray, Class),
    AllNull,
}

#[derive(Clone, Copy)]
enum Class {
    Int,
    Float,
    Dec,
    Text,
}

impl Col {
    /// `sql` keeps binary, dates and timestamps typed; otherwise they are grid text.
    fn new(col: &ArrayRef, sql: bool) -> Col {
        let col = match col.data_type() {
            DataType::Dictionary(_, v) => cast(col, v).unwrap_or_else(|_| Arc::clone(col)),
            _ => Arc::clone(col),
        };
        match col.data_type() {
            DataType::Null => Col::AllNull,
            DataType::Boolean => Col::Bool(col.as_boolean().clone()),
            DataType::Utf8 | DataType::LargeUtf8 => Col::Str(col),
            DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) if sql => {
                Col::Bytes(col)
            }
            DataType::Date32 if sql => Col::Date32(col),
            DataType::Date64 if sql => Col::Date64(col),
            DataType::Timestamp(unit, _) if sql => Col::Ts(match unit {
                TimeUnit::Second => Ts::S(col.as_primitive().clone()),
                TimeUnit::Millisecond => Ts::Ms(col.as_primitive().clone()),
                TimeUnit::Microsecond => Ts::Us(col.as_primitive().clone()),
                TimeUnit::Nanosecond => Ts::Ns(col.as_primitive().clone()),
            }),
            DataType::Float16 | DataType::Float32 | DataType::Float64 => {
                // Arrow's display rounds floats to 16 digits; `{:?}` is the
                // shortest text that parses back to the same value.
                let text: StringArray = match col.data_type() {
                    DataType::Float16 => col
                        .as_primitive::<arrow::datatypes::Float16Type>()
                        .iter()
                        .map(|v| v.map(|x| format!("{:?}", x.to_f32())))
                        .collect(),
                    DataType::Float32 => col
                        .as_primitive::<arrow::datatypes::Float32Type>()
                        .iter()
                        .map(|v| v.map(|x| format!("{x:?}")))
                        .collect(),
                    _ => col
                        .as_primitive::<arrow::datatypes::Float64Type>()
                        .iter()
                        .map(|v| v.map(|x| format!("{x:?}")))
                        .collect(),
                };
                Col::Rendered(text, Class::Float)
            }
            dt => {
                let class = match dt {
                    DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64 => Class::Int,
                    DataType::Decimal32(..)
                    | DataType::Decimal64(..)
                    | DataType::Decimal128(..)
                    | DataType::Decimal256(..) => Class::Dec,
                    _ => Class::Text,
                };
                let one = RecordBatch::try_new(
                    Arc::new(Schema::new(vec![Field::new("c", dt.clone(), true)])),
                    vec![Arc::clone(&col)],
                )
                .expect("one column matches its own schema");
                let text = render_for_filter(&one);
                Col::Rendered(text.column(0).as_string::<i32>().clone(), class)
            }
        }
    }

    fn cell(&self, i: usize) -> Cell<'_> {
        match self {
            Col::AllNull => Cell::Null,
            Col::Bool(a) => {
                if a.is_null(i) {
                    Cell::Null
                } else {
                    Cell::Bool(a.value(i))
                }
            }
            Col::Str(a) => {
                if a.is_null(i) {
                    Cell::Null
                } else if let DataType::Utf8 = a.data_type() {
                    Cell::Text(a.as_string::<i32>().value(i))
                } else {
                    Cell::Text(a.as_string::<i64>().value(i))
                }
            }
            Col::Bytes(a) => {
                if a.is_null(i) {
                    Cell::Null
                } else {
                    Cell::Bytes(match a.data_type() {
                        DataType::Binary => a.as_binary::<i32>().value(i),
                        DataType::LargeBinary => a.as_binary::<i64>().value(i),
                        _ => a.as_fixed_size_binary().value(i),
                    })
                }
            }
            Col::Date32(a) => {
                if a.is_null(i) {
                    Cell::Null
                } else {
                    let v: i64 = a
                        .as_primitive::<arrow::datatypes::Date32Type>()
                        .value(i)
                        .into();
                    Cell::Date(v)
                }
            }
            Col::Date64(a) => {
                if a.is_null(i) {
                    Cell::Null
                } else {
                    let ms = a.as_primitive::<arrow::datatypes::Date64Type>().value(i);
                    Cell::Date(ms.div_euclid(86_400_000))
                }
            }
            Col::Ts(t) => {
                let (null, micros) = match t {
                    Ts::S(a) => (a.is_null(i), a.value(i) as i128 * 1_000_000),
                    Ts::Ms(a) => (a.is_null(i), a.value(i) as i128 * 1_000),
                    Ts::Us(a) => (a.is_null(i), a.value(i) as i128),
                    Ts::Ns(a) => (a.is_null(i), (a.value(i) as i128).div_euclid(1_000)),
                };
                if null {
                    Cell::Null
                } else {
                    Cell::Ts(micros)
                }
            }
            Col::Rendered(a, class) => {
                if a.is_null(i) {
                    Cell::Null
                } else {
                    let s = a.value(i);
                    match class {
                        Class::Int => Cell::Int(s),
                        Class::Float => Cell::Float(s),
                        Class::Dec => Cell::Dec(s),
                        Class::Text => Cell::Text(s),
                    }
                }
            }
        }
    }
}

fn cols_of(batch: &RecordBatch, sql: bool) -> Vec<Col> {
    batch.columns().iter().map(|c| Col::new(c, sql)).collect()
}

// ---------------------------------------------------------------- shared

/// Rows of the next window, from the output bytes per row of the last one.
struct Sizer {
    rows: usize,
}

impl Sizer {
    fn new() -> Sizer {
        Sizer { rows: 1 }
    }

    fn next(&self, left: usize) -> usize {
        self.rows.min(left)
    }

    /// A window of `rows` rows wrote `bytes` bytes.
    fn measured(&mut self, rows: usize, bytes: usize) {
        let per_row = (bytes / rows.max(1)).max(1);
        self.rows = (WINDOW_TARGET_BYTES / per_row)
            .clamp(1, WINDOW_ROWS)
            .min(self.rows.saturating_mul(8));
    }
}

/// Writes `buf` to `out` and empties it; returns the bytes written.
fn flush(out: &mut dyn Write, buf: &mut String) -> Result<usize, ViewerError> {
    let n = buf.len();
    if n > 0 {
        out.write_all(buf.as_bytes()).map_err(io_err)?;
        buf.clear();
    }
    Ok(n)
}

/// Writes one row: columns of the window, row in the window, row in the view,
/// output buffer.
type RowFn<'a> = dyn FnMut(&[Col], usize, usize, &mut String) -> Result<(), ViewerError> + 'a;

/// Calls `f(cols, r, row, buf)` for each of the first `n` rows of the view,
/// read in windows sized by [`Sizer`]. `buf` is written to `out` once it holds
/// [`FLUSH_BYTES`] and at the end of each window, after which progress is
/// reported.
fn for_each_window(
    session: &Session,
    n: usize,
    sql: bool,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
    f: &mut RowFn,
) -> Result<(), ViewerError> {
    let mut buf = String::new();
    let mut sizer = Sizer::new();
    let mut offset = 0;
    while offset < n {
        check_cancel(cancel)?;
        let batch = session.view_window(offset, sizer.next(n - offset))?;
        let rows = batch.num_rows();
        if rows == 0 {
            return Err(ViewerError::Io("the view ended before the export".into()));
        }
        let cols = cols_of(&batch, sql);
        let mut written = 0;
        for r in 0..rows {
            f(&cols, r, offset + r, &mut buf)?;
            if buf.len() >= FLUSH_BYTES {
                written += flush(out, &mut buf)?;
            }
        }
        written += flush(out, &mut buf)?;
        sizer.measured(rows, written);
        offset += rows;
        progress(offset as u64);
    }
    Ok(())
}

fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(c) if c.is_ascii_digit() => {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

fn finite(s: &str) -> bool {
    s.parse::<f64>().is_ok_and(f64::is_finite)
}

/// (year, month, day) of a day count since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn push_date(out: &mut String, days: i64) {
    let (y, m, d) = civil_from_days(days);
    let _ = write!(out, "{y:04}-{m:02}-{d:02}");
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
}

fn no_columns(schema: &SchemaRef) -> Result<(), ViewerError> {
    if schema.fields().is_empty() {
        Err(ViewerError::Io("the view has no columns to export".into()))
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- entry

/// Writes the first `max_rows` rows (all when `None`) of the current view of
/// `session` to `out` in `format`, and returns the rows written.
///
/// `progress` gets the rows done so far after each window (non-decreasing; for a
/// transposed CSV it is scaled by the columns done). `cancel` is checked before
/// each window and gives `ViewerError::Cancelled`. Invalid `opts` for `format`
/// give an `Io` error before anything is written. Output already written is
/// not undone on an error: the caller owns the temp file.
pub fn write_export(
    session: &Session,
    format: Format,
    opts: &ExportOptions,
    out: &mut dyn Write,
    max_rows: Option<usize>,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<u64, ViewerError> {
    opts.validate(format)?;
    check_cancel(cancel)?;
    let schema = session.view_window(0, 0)?.schema();
    no_columns(&schema)?;
    let total = session.view_len();
    let n = max_rows.map_or(total, |m| m.min(total));
    match format {
        Format::Csv if opts.transpose => {
            csv_transposed(session, &schema, n, opts, out, progress, cancel)?
        }
        Format::Csv => csv(session, &schema, n, opts, out, progress, cancel)?,
        Format::Json => json(session, &schema, n, out, progress, cancel)?,
        Format::SqlMulti | Format::SqlSingle => {
            let per = if format == Format::SqlSingle {
                1
            } else {
                opts.rows_per_statement
            };
            sql(session, &schema, n, opts, per, out, progress, cancel)?
        }
    }
    Ok(n as u64)
}

// ---------------------------------------------------------------- CSV

fn csv_field(buf: &mut String, s: &str, neutralise: bool) {
    let prefix = neutralise && s.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let quote = s.contains([',', '"', '\r', '\n']);
    if quote {
        buf.push('"');
    }
    if prefix {
        buf.push('\'');
    }
    if quote {
        for c in s.chars() {
            if c == '"' {
                buf.push('"');
            }
            buf.push(c);
        }
        buf.push('"');
    } else {
        buf.push_str(s);
    }
}

fn csv_cell(buf: &mut String, cell: &Cell<'_>, neutralise: bool) {
    match cell {
        Cell::Null => {}
        Cell::Bool(b) => buf.push_str(if *b { "true" } else { "false" }),
        // Numbers are never neutralised: a negative number starts with `-`.
        Cell::Int(s) | Cell::Float(s) | Cell::Dec(s) => buf.push_str(s),
        Cell::Text(s) => csv_field(buf, s, neutralise),
        // Binary, dates and timestamps are rendered as text for CSV.
        Cell::Bytes(_) | Cell::Date(_) | Cell::Ts(_) => unreachable!("typed only for sql"),
    }
}

/// Ends a CSV line. A line that is one empty field is written `""`, so that
/// readers that skip blank lines keep the row.
fn csv_end_line(buf: &mut String, line_start: usize, fields: usize) {
    if fields == 1 && buf.len() == line_start {
        buf.push_str("\"\"");
    }
    buf.push('\n');
}

fn csv(
    session: &Session,
    schema: &SchemaRef,
    n: usize,
    opts: &ExportOptions,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<(), ViewerError> {
    let neutralise = opts.neutralise_formulas;
    if opts.header {
        let mut line = String::new();
        // With a row header the empty corner field comes first: `,a,b`.
        let mut fields = usize::from(opts.row_header);
        for f in schema.fields() {
            if fields > 0 {
                line.push(',');
            }
            fields += 1;
            csv_field(&mut line, f.name(), neutralise);
        }
        csv_end_line(&mut line, 0, fields);
        out.write_all(line.as_bytes()).map_err(io_err)?;
    }
    let row_header = opts.row_header;
    for_each_window(
        session,
        n,
        false,
        out,
        progress,
        cancel,
        &mut |cols, r, row, buf| {
            let start = buf.len();
            if row_header {
                let _ = write!(buf, "{}", row + 1);
            }
            for (c, col) in cols.iter().enumerate() {
                if c > 0 || row_header {
                    buf.push(',');
                }
                csv_cell(buf, &col.cell(r), neutralise);
            }
            csv_end_line(buf, start, cols.len() + usize::from(row_header));
            Ok(())
        },
    )
}

fn csv_transposed(
    session: &Session,
    schema: &SchemaRef,
    n: usize,
    opts: &ExportOptions,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<(), ViewerError> {
    let neutralise = opts.neutralise_formulas;
    let ncols = schema.fields().len();
    if opts.row_header {
        // Row numbers, over an empty corner field when there is a names column.
        let mut line = String::new();
        // With names the empty corner field comes first: `,1,2`.
        let mut fields = usize::from(opts.header);
        for r in 1..=n {
            if fields > 0 {
                line.push(',');
            }
            fields += 1;
            let _ = write!(line, "{r}");
            if line.len() > 1 << 16 {
                out.write_all(line.as_bytes()).map_err(io_err)?;
                line.clear();
                check_cancel(cancel)?;
            }
        }
        csv_end_line(&mut line, 0, fields);
        out.write_all(line.as_bytes()).map_err(io_err)?;
    }
    let mut buf = String::new();
    for (c, field) in schema.fields().iter().enumerate() {
        buf.clear();
        let mut fields = 0;
        let mut line_bytes = 0;
        if opts.header {
            csv_field(&mut buf, field.name(), neutralise);
            fields += 1;
        }
        let mut sizer = Sizer::new();
        let mut offset = 0;
        while offset < n {
            check_cancel(cancel)?;
            let arr =
                session.view_column_window(c, offset as u64, sizer.next(n - offset) as u64)?;
            let rows = arr.len();
            if rows == 0 {
                return Err(ViewerError::Io("the view ended before the export".into()));
            }
            let col = Col::new(&arr, false);
            let mut written = 0;
            for r in 0..rows {
                if fields > 0 {
                    buf.push(',');
                }
                fields += 1;
                csv_cell(&mut buf, &col.cell(r), neutralise);
                if buf.len() >= FLUSH_BYTES {
                    written += flush(out, &mut buf)?;
                }
            }
            written += flush(out, &mut buf)?;
            line_bytes += written;
            sizer.measured(rows, written);
            offset += rows;
            progress(((c * n + offset) / ncols) as u64);
        }
        // With names and no rows the name is still in `buf`.
        line_bytes += buf.len();
        out.write_all(buf.as_bytes()).map_err(io_err)?;
        // A line that is one empty field is written `""` (see `csv_end_line`).
        let end: &[u8] = if fields == 1 && line_bytes == 0 {
            b"\"\"\n"
        } else {
            b"\n"
        };
        out.write_all(end).map_err(io_err)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- JSON

fn json(
    session: &Session,
    schema: &SchemaRef,
    n: usize,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<(), ViewerError> {
    let mut names = Vec::with_capacity(schema.fields().len());
    for f in schema.fields() {
        let mut s = String::new();
        write_json_str(&mut s, f.name());
        s.push(':');
        names.push(s);
    }
    out.write_all(if n == 0 { b"[]\n" } else { b"[\n" })
        .map_err(io_err)?;
    for_each_window(
        session,
        n,
        false,
        out,
        progress,
        cancel,
        &mut |cols, r, row, buf| {
            if row > 0 {
                buf.push_str(",\n");
            }
            buf.push('{');
            for (c, col) in cols.iter().enumerate() {
                if c > 0 {
                    buf.push(',');
                }
                buf.push_str(&names[c]);
                json_cell(buf, &col.cell(r));
            }
            buf.push('}');
            Ok(())
        },
    )?;
    if n > 0 {
        out.write_all(b"\n]\n").map_err(io_err)?;
    }
    Ok(())
}

fn json_cell(buf: &mut String, cell: &Cell<'_>) {
    match cell {
        Cell::Null => buf.push_str("null"),
        Cell::Bool(b) => buf.push_str(if *b { "true" } else { "false" }),
        Cell::Int(s) => buf.push_str(s),
        Cell::Float(s) if finite(s) && is_json_number(s) => buf.push_str(s),
        // Decimals keep every digit as a string; non-finite floats cannot be numbers.
        Cell::Float(s) | Cell::Dec(s) | Cell::Text(s) => write_json_str(buf, s),
        Cell::Bytes(_) | Cell::Date(_) | Cell::Ts(_) => unreachable!("typed only for sql"),
    }
}

// ---------------------------------------------------------------- SQL

/// First line of every SQL export.
pub const SQL_NOTE: &str = "-- Standard SQL (ANSI quoting). For MySQL/MariaDB run with sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES.\n";

fn sql_string(buf: &mut String, s: &str) {
    buf.push('\'');
    for c in s.chars() {
        if c == '\'' {
            buf.push('\'');
        }
        buf.push(c);
    }
    buf.push('\'');
}

fn sql_ident(buf: &mut String, s: &str) {
    buf.push('"');
    for c in s.chars() {
        if c == '"' {
            buf.push('"');
        }
        buf.push(c);
    }
    buf.push('"');
}

fn sql_cell(buf: &mut String, cell: &Cell<'_>) {
    match cell {
        Cell::Null => buf.push_str("NULL"),
        Cell::Bool(b) => buf.push_str(if *b { "TRUE" } else { "FALSE" }),
        Cell::Int(s) | Cell::Dec(s) => buf.push_str(s),
        Cell::Float(s) if finite(s) => buf.push_str(s),
        Cell::Float(_) => buf.push_str("NULL"),
        Cell::Text(s) => sql_string(buf, s),
        Cell::Bytes(b) => {
            buf.push_str("X'");
            push_hex(buf, b);
            buf.push('\'');
        }
        Cell::Date(d) => {
            buf.push_str("DATE '");
            push_date(buf, *d);
            buf.push('\'');
        }
        Cell::Ts(us) => {
            let days = us.div_euclid(86_400_000_000) as i64;
            let rem = us.rem_euclid(86_400_000_000) as i64;
            buf.push_str("TIMESTAMP '");
            push_date(buf, days);
            let secs = rem / 1_000_000;
            let _ = write!(
                buf,
                " {:02}:{:02}:{:02}",
                secs / 3_600,
                secs / 60 % 60,
                secs % 60
            );
            if rem % 1_000_000 != 0 {
                let _ = write!(buf, ".{:06}", rem % 1_000_000);
            }
            buf.push('\'');
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sql(
    session: &Session,
    schema: &SchemaRef,
    n: usize,
    opts: &ExportOptions,
    per: usize,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<(), ViewerError> {
    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    if let Some(bad) = names.iter().find(|n| n.contains('\0')) {
        return Err(ViewerError::Io(format!(
            "column name {:?} holds a NUL character, which cannot be written safely as a SQL identifier",
            bad
        )));
    }
    out.write_all(SQL_NOTE.as_bytes()).map_err(io_err)?;
    let mut head = String::from("INSERT INTO ");
    sql_ident(&mut head, &opts.sanitised_table_name());
    head.push_str(" (");
    for (i, f) in schema.fields().iter().enumerate() {
        if i > 0 {
            head.push_str(", ");
        }
        sql_ident(&mut head, f.name());
    }
    head.push_str(") VALUES\n");
    for_each_window(
        session,
        n,
        true,
        out,
        progress,
        cancel,
        &mut |cols, r, row, buf| {
            if row % per == 0 {
                buf.push_str(&head);
            }
            buf.push('(');
            for (c, col) in cols.iter().enumerate() {
                if c > 0 {
                    buf.push_str(", ");
                }
                let cell = col.cell(r);
                if let Cell::Text(t) = &cell {
                    if t.contains('\0') {
                        return Err(ViewerError::Io(format!(
                            "column \"{}\" row {} holds a NUL character, which cannot be written safely as a SQL string literal",
                            names[c].replace('\0', "\\0"),
                            row + 1
                        )));
                    }
                }
                sql_cell(buf, &cell);
            }
            buf.push(')');
            if (row + 1) % per == 0 || row + 1 == n {
                buf.push_str(";\n");
            } else {
                buf.push_str(",\n");
            }
            Ok(())
        },
    )
}

// ---------------------------------------------------------------- targets

/// Largest text [`export_text`] returns (16 MiB), also its default cap. JSON
/// escaping can grow it at most six times, which stays below the frame limit.
pub const MAX_EXPORT_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// What [`export_to_file`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileExport {
    /// Rows written.
    pub rows: u64,
    /// Bytes in the target file.
    pub bytes: u64,
}

/// Name of the temp file for request `id`: `.bdfv-export-<pid>-<id>.tmp`.
pub fn temp_file_name(id: u64) -> String {
    format!(".bdfv-export-{}-{id}.tmp", std::process::id())
}

fn io_at(what: &str, path: &Path, e: &std::io::Error) -> ViewerError {
    ViewerError::Io(format!("{what} {}: {e}", path.display()))
}

/// The target as it is now: refuses a symlink, anything but a regular file,
/// and an existing file unless `overwrite`. Returns its metadata if it exists.
fn check_target(target: &Path, overwrite: bool) -> Result<Option<fs::Metadata>, ViewerError> {
    match fs::symlink_metadata(target) {
        Ok(m) if m.file_type().is_symlink() => Err(ViewerError::Io(format!(
            "{} is a symbolic link; choose the file it points to or another name",
            target.display()
        ))),
        Ok(m) if !m.is_file() => Err(ViewerError::Io(format!(
            "{} is not a regular file",
            target.display()
        ))),
        Ok(_) if !overwrite => Err(ViewerError::Io(format!(
            "file already exists: {}",
            target.display()
        ))),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_at("cannot check", target, &e)),
    }
}

/// Identity of the file at `p` (symlinks followed): device and inode on Unix,
/// volume serial number and file index on Windows. `None` where neither exists.
#[cfg(unix)]
fn file_id(p: &Path) -> std::io::Result<Option<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(p)?;
    Ok(Some((m.dev(), m.ino())))
}

#[cfg(windows)]
fn file_id(p: &Path) -> std::io::Result<Option<(u64, u64)>> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    };
    // No access rights are needed to read the identity, so this also works
    // for files another process holds open.
    let f = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(p)?;
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of
    // this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the lifetime of `f` and `info` is a valid
    // out pointer.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(Some((u64::from(info.dwVolumeSerialNumber), index)))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_: &Path) -> std::io::Result<Option<(u64, u64)>> {
    Ok(None)
}

/// Refuses a target that is the open source file. Always compares the
/// canonical parent joined with the name as typed; for an existing target it
/// also compares the target's own canonical path (which resolves case and
/// short-name aliases on case-insensitive file systems) and the file identity
/// (device and inode, or volume and file index), which covers hardlinks.
fn check_not_source(
    source: &Path,
    target: &Path,
    parent: &Path,
    name: &std::ffi::OsStr,
    exists: bool,
) -> Result<(), ViewerError> {
    let refuse = || {
        Err(ViewerError::Io(
            "the export target is the open file; choose another file".into(),
        ))
    };
    let canon_source = fs::canonicalize(source).ok();
    let canon_typed = fs::canonicalize(parent).ok().map(|p| p.join(name));
    if canon_source.is_some() && canon_source == canon_typed {
        return refuse();
    }
    if !exists {
        return Ok(());
    }
    let canon_target = fs::canonicalize(target).map_err(|e| io_at("cannot check", target, &e))?;
    if canon_source.as_ref() == Some(&canon_target) {
        return refuse();
    }
    // A source that can no longer be read cannot be overwritten through the target.
    if let Ok(Some(src)) = file_id(source) {
        let t = file_id(target).map_err(|e| io_at("cannot check", target, &e))?;
        if t == Some(src) {
            return refuse();
        }
    }
    Ok(())
}

/// Removes the temp file when dropped unless it was renamed.
struct TempFile {
    path: PathBuf,
    renamed: bool,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_temp(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    // `create_new` fails on any existing entry, a symlink included, so the
    // temp file is never opened through a link.
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// Counts the bytes that reach the inner writer.
struct Counting<W> {
    inner: W,
    bytes: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(b)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Writes the current view of `session` to the file `target` (request `id`).
///
/// File safety: `target` must be absolute, its parent an existing directory,
/// and it must not be a symlink, a non-regular file, the open source file
/// (canonical path, or file identity) or, unless `overwrite`, an existing
/// file. The rows go to `<parent>/.bdfv-export-<pid>-<id>.tmp`, created new
/// with mode 0600 (an existing entry of that name, a symlink included, is an
/// error and is left alone), which is synced and then renamed onto `target`. On any
/// error or cancel the temp file is removed and `target` is left as it was.
/// Refusals and failures are `Io` errors with a readable message.
#[allow(clippy::too_many_arguments)]
pub fn export_to_file(
    session: &Session,
    format: Format,
    opts: &ExportOptions,
    target: &Path,
    overwrite: bool,
    id: u64,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<FileExport, ViewerError> {
    check_cancel(cancel)?;
    opts.validate(format)?;
    if !target.is_absolute() {
        return Err(ViewerError::Io(format!(
            "export path must be absolute: {}",
            target.display()
        )));
    }
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(ViewerError::Io(format!(
            "export path has no file name: {}",
            target.display()
        )));
    };
    match fs::metadata(parent) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(ViewerError::Io(format!(
                "{} is not a folder",
                parent.display()
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ViewerError::Io(format!(
                "folder does not exist: {}",
                parent.display()
            )))
        }
        Err(e) => return Err(io_at("cannot use folder", parent, &e)),
    }
    let existing = check_target(target, overwrite)?;
    check_not_source(
        session.source_path(),
        target,
        parent,
        name,
        existing.is_some(),
    )?;

    let tmp_path = parent.join(temp_file_name(id));
    let file = create_temp(&tmp_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            ViewerError::Io(format!(
                "a leftover export temp file is in the way: {}; remove it and try again",
                tmp_path.display()
            ))
        } else {
            io_at("cannot create a file in", parent, &e)
        }
    })?;
    let mut tmp = TempFile {
        path: tmp_path,
        renamed: false,
    };
    let mut out = std::io::BufWriter::with_capacity(
        1 << 16,
        Counting {
            inner: file,
            bytes: 0,
        },
    );
    let rows = write_export(session, format, opts, &mut out, None, progress, cancel)?;
    let counting = out.into_inner().map_err(|e| io_err(e.into_error()))?;
    counting.inner.sync_all().map_err(io_err)?;
    let bytes = counting.bytes;
    drop(counting);
    check_cancel(cancel)?;
    // Checked again just before the rename, in case the target appeared meanwhile.
    let existing = check_target(target, overwrite)?;
    check_not_source(
        session.source_path(),
        target,
        parent,
        name,
        existing.is_some(),
    )?;
    fs::rename(&tmp.path, target).map_err(|e| io_at("cannot write", target, &e))?;
    tmp.renamed = true;
    #[cfg(unix)]
    if let Ok(d) = File::open(parent) {
        let _ = d.sync_all();
    }
    Ok(FileExport { rows, bytes })
}

/// Keeps at most `cap` bytes, then fails every write so the export stops.
struct Capped {
    buf: Vec<u8>,
    cap: usize,
    full: bool,
}

impl Write for Capped {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let room = self.cap - self.buf.len();
        if b.len() > room {
            self.buf.extend_from_slice(&b[..room]);
            self.full = true;
            return Err(std::io::Error::other("text cap reached"));
        }
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The export as text: the first `max_rows` rows (all when `None`), cut to at
/// most `max_bytes` bytes (default and maximum [`MAX_EXPORT_TEXT_BYTES`]) at a
/// character boundary. `truncated` is true when rows were left out or the
/// text was cut. Checks `cancel` on entry and per window. The export stops at
/// the first write that would pass the cap (writes come at row boundaries, about
/// every [`FLUSH_BYTES`]), so no more of the view is read than the cap needs.
pub fn export_text(
    session: &Session,
    format: Format,
    opts: &ExportOptions,
    max_rows: Option<usize>,
    max_bytes: Option<usize>,
    cancel: &AtomicBool,
) -> Result<(String, bool), ViewerError> {
    check_cancel(cancel)?;
    let cap = max_bytes.unwrap_or(MAX_EXPORT_TEXT_BYTES);
    if cap == 0 || cap > MAX_EXPORT_TEXT_BYTES {
        return Err(ViewerError::Io(format!(
            "max_bytes must be between 1 and {MAX_EXPORT_TEXT_BYTES}"
        )));
    }
    let mut out = Capped {
        buf: Vec::new(),
        cap,
        full: false,
    };
    let res = write_export(
        session,
        format,
        opts,
        &mut out,
        max_rows,
        &mut |_| {},
        cancel,
    );
    let truncated = match res {
        Ok(rows) => (rows as usize) < session.view_len(),
        Err(_) if out.full => true,
        Err(e) => return Err(e),
    };
    let mut buf = out.buf;
    if out.full {
        // Cut back to a character boundary.
        let keep = match std::str::from_utf8(&buf) {
            Ok(_) => buf.len(),
            Err(e) => e.valid_up_to(),
        };
        buf.truncate(keep);
    }
    let text = String::from_utf8(buf)
        .map_err(|_| ViewerError::Io("export text is not valid UTF-8".into()))?;
    Ok((text, truncated))
}
