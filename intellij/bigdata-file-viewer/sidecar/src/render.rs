//! Display rendering: turns any Arrow batch into one the UI can show as text.
//!
//! Bool, integer, 32 and 64-bit float and Utf8 columns stay typed (Utf8 gets
//! truncated). Half floats (Float16) are widened to Float32.
//! Every other column becomes Utf8:
//! - scalars use their plain text (`12.50`, `2024-01-31`, `2024-01-01T00:00:00.123Z`,
//!   `0xdeadbeef`);
//! - struct, list and map values become compact JSON-like text, for example
//!   `{"city":"Paris","zip":75001}`.
//!
//! Nulls stay null, they never turn into the text "null" (inside JSON text a
//! null element is the JSON literal `null`).

use std::fmt::Write as _;
use std::sync::Arc;

use arrow::array::{
    as_largestring_array, as_string_array, Array, ArrayRef, AsArray, RecordBatch, StringArray,
};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Field, Schema};
use arrow::util::display::{ArrayFormatter, FormatOptions};

/// Longest cell, in chars, kept from a text value.
pub const MAX_CELL_CHARS: usize = 10_000;

/// Field metadata key set by the Avro reader on Utf8 fields that hold JSON
/// text already (unions, recursive types). Inside a struct, list or map such
/// text is written as is, not as a quoted string.
pub const JSON_TEXT_KEY: &str = "bdfv.json_text";

fn is_json_text(f: &Field) -> bool {
    f.metadata().contains_key(JSON_TEXT_KEY)
}

const ELLIPSIS: char = '…';

/// Cuts `s` to `MAX_CELL_CHARS` chars of content and appends `…`, so a cut
/// cell is `MAX_CELL_CHARS + 1` chars long. Cuts on a char boundary.
fn truncate_cell(s: &str) -> Option<String> {
    truncate_to(s, MAX_CELL_CHARS)
}

/// Like `truncate_cell` with an explicit char limit.
fn truncate_to(s: &str, max_chars: usize) -> Option<String> {
    let (cut, _) = s.char_indices().nth(max_chars)?;
    let mut out = String::with_capacity(cut + ELLIPSIS.len_utf8());
    out.push_str(&s[..cut]);
    out.push(ELLIPSIS);
    Some(out)
}

fn finish_cell(mut s: String) -> String {
    match truncate_cell(&s) {
        Some(cut) => cut,
        None => {
            s.shrink_to_fit();
            s
        }
    }
}

/// Renders `batch` for display. See the module docs for the rules.
pub fn render_for_display(batch: &RecordBatch) -> RecordBatch {
    let mut fields = Vec::with_capacity(batch.num_columns());
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(batch.num_columns());
    for (field, col) in batch.schema().fields().iter().zip(batch.columns()) {
        let (dt, arr) = render_column(col);
        fields.push(Field::new(field.name(), dt, true));
        columns.push(arr);
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), columns)
        .expect("rendered columns match the rendered schema")
}

/// Display text of every column of `batch` as Utf8, with no cell cut, for the
/// filter engine: matching on a cut cell would give wrong answers for text past
/// the cut. Nulls stay null. The caller renders in windows to bound memory.
pub fn render_for_filter(batch: &RecordBatch) -> RecordBatch {
    let mut fields = Vec::with_capacity(batch.num_columns());
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(batch.num_columns());
    for (field, col) in batch.schema().fields().iter().zip(batch.columns()) {
        let out: StringArray = (0..col.len())
            .map(|i| (!is_null(col.as_ref(), i)).then(|| cell_text(col.as_ref(), i)))
            .collect();
        fields.push(Field::new(field.name(), DataType::Utf8, true));
        columns.push(Arc::new(out));
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), columns)
        .expect("rendered columns match the rendered schema")
}

/// Smallest per-cell char cap a page is shrunk to.
const MIN_CELL_CHARS: usize = 8;

/// Bytes `batch` takes in an Arrow IPC frame, close enough for a budget: the
/// text of Utf8 columns plus their offsets, and the memory of the other columns.
fn payload_bytes(batch: &RecordBatch) -> usize {
    batch
        .columns()
        .iter()
        .map(|c| match c.data_type() {
            DataType::Utf8 => {
                let a = as_string_array(c);
                let text = a.value_offsets().last().copied().unwrap_or(0)
                    - a.value_offsets().first().copied().unwrap_or(0);
                text as usize + 4 * (a.len() + 1)
            }
            _ => c.get_array_memory_size(),
        })
        .sum()
}

/// Cuts every Utf8 cell of an already rendered batch to `max_chars`.
fn recut(batch: &RecordBatch, max_chars: usize) -> RecordBatch {
    let columns: Vec<ArrayRef> = batch
        .columns()
        .iter()
        .map(|c| match c.data_type() {
            DataType::Utf8 => {
                let out: StringArray = as_string_array(c)
                    .iter()
                    .map(|v| v.map(|s| truncate_to(s, max_chars).unwrap_or_else(|| s.to_string())))
                    .collect();
                Arc::new(out) as ArrayRef
            }
            _ => Arc::clone(c),
        })
        .collect();
    RecordBatch::try_new(batch.schema(), columns).expect("recut keeps the schema and row count")
}

/// Takes a batch from `render_for_display` and, while its payload exceeds
/// `max_bytes`, lowers the per-cell char cap (never below `MIN_CELL_CHARS`) and
/// cuts the cells again, each with the `…` mark. A page that fits is returned
/// unchanged. The rows are never dropped: the protocol returns what was asked.
pub fn render_for_display_within(rendered: RecordBatch, max_bytes: usize) -> RecordBatch {
    let mut out = rendered;
    let mut cap = MAX_CELL_CHARS;
    loop {
        let bytes = payload_bytes(&out);
        if bytes <= max_bytes || cap <= MIN_CELL_CHARS {
            return out;
        }
        // Text shrinks about in step with the cap; aim 10% under the budget.
        let scaled = (cap as u128 * max_bytes as u128 * 9 / (bytes as u128 * 10)) as usize;
        cap = scaled.min(cap - 1).max(MIN_CELL_CHARS);
        out = recut(&out, cap);
    }
}

fn render_column(col: &ArrayRef) -> (DataType, ArrayRef) {
    match col.data_type() {
        dt if is_kept_typed(dt) => (dt.clone(), Arc::clone(col)),
        // The plugin decodes only 32 and 64-bit floats, so half floats are
        // widened (exact, and NaN and the infinities are kept).
        DataType::Float16 => match cast(col, &DataType::Float32) {
            Ok(wide) => (DataType::Float32, wide),
            Err(_) => text_column(col),
        },
        DataType::Utf8 => {
            let a = as_string_array(col);
            let out: StringArray = a.iter().map(|v| v.map(cut_or_copy)).collect();
            (DataType::Utf8, Arc::new(out))
        }
        DataType::LargeUtf8 => {
            let a = as_largestring_array(col);
            let out: StringArray = a.iter().map(|v| v.map(cut_or_copy)).collect();
            (DataType::Utf8, Arc::new(out))
        }
        _ => text_column(col),
    }
}

fn text_column(col: &ArrayRef) -> (DataType, ArrayRef) {
    let out: StringArray = (0..col.len())
        .map(|i| {
            if is_null(col.as_ref(), i) {
                None
            } else {
                Some(finish_cell(cell_text(col.as_ref(), i)))
            }
        })
        .collect();
    (DataType::Utf8, Arc::new(out))
}

/// `Array::is_null` ignores NullArray (it has no validity buffer), so use the
/// logical nulls, which count every NullArray element as null.
fn is_null(a: &dyn Array, i: usize) -> bool {
    a.logical_nulls().is_some_and(|n| n.is_null(i))
}

fn cut_or_copy(s: &str) -> String {
    truncate_cell(s).unwrap_or_else(|| s.to_string())
}

fn is_kept_typed(dt: &DataType) -> bool {
    matches!(
        dt,
        DataType::Boolean
            | DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64
            | DataType::Float32
            | DataType::Float64
    )
}

/// Plain text of a non-null top-level cell.
fn cell_text(a: &dyn Array, i: usize) -> String {
    match a.data_type() {
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::Map(..)
        | DataType::FixedSizeList(..) => {
            let mut s = String::new();
            write_json(&mut s, a, i);
            s
        }
        DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) => hex(a, i),
        _ => scalar_text(a, i),
    }
}

/// `0x` followed by the bytes in lower-case hex. Shared with the Avro reader.
pub(crate) fn hex_of(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn hex(a: &dyn Array, i: usize) -> String {
    match a.data_type() {
        DataType::Binary => hex_of(a.as_binary::<i32>().value(i)),
        DataType::LargeBinary => hex_of(a.as_binary::<i64>().value(i)),
        _ => hex_of(a.as_fixed_size_binary().value(i)),
    }
}

/// Text of a scalar through Arrow's display code; timestamps with a zone get
/// the ISO-8601 `Z` suffix when the offset is UTC.
fn scalar_text(a: &dyn Array, i: usize) -> String {
    let opts = FormatOptions::default();
    let text = match ArrayFormatter::try_new(a, &opts) {
        Ok(f) => f.value(i).to_string(),
        // A value Arrow cannot format (for example an unknown time zone name)
        // is shown as a marked placeholder, never as plausible data.
        Err(_) => format!("<unrenderable {}>", a.data_type()),
    };
    match a.data_type() {
        DataType::Timestamp(_, Some(_)) => match text.strip_suffix("+00:00") {
            Some(base) => format!("{base}Z"),
            None => text,
        },
        _ => text,
    }
}

/// Appends `s` as a quoted, escaped JSON string. Shared with the Avro reader.
pub(crate) fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Appends element `i` of `a` as JSON-like text.
fn write_json(out: &mut String, a: &dyn Array, i: usize) {
    write_json_as(out, a, i, false);
}

/// Like `write_json`; with `raw` a Utf8 value is JSON text and is written as is.
fn write_json_as(out: &mut String, a: &dyn Array, i: usize, raw: bool) {
    if is_null(a, i) {
        out.push_str("null");
        return;
    }
    match a.data_type() {
        DataType::Utf8 if raw => out.push_str(a.as_string::<i32>().value(i)),
        DataType::Boolean
        | DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64
        | DataType::Decimal128(..)
        | DataType::Decimal256(..) => out.push_str(&scalar_text(a, i)),
        DataType::Float16 | DataType::Float32 | DataType::Float64 => {
            let t = scalar_text(a, i);
            if t.parse::<f64>().is_ok_and(f64::is_finite) {
                out.push_str(&t);
            } else {
                write_json_str(out, &t);
            }
        }
        DataType::Utf8 => write_json_str(out, a.as_string::<i32>().value(i)),
        DataType::LargeUtf8 => write_json_str(out, a.as_string::<i64>().value(i)),
        DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) => {
            write_json_str(out, &hex(a, i))
        }
        DataType::Struct(fields) => {
            let s = a.as_struct();
            out.push('{');
            for (n, f) in fields.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                write_json_str(out, f.name());
                out.push(':');
                write_json_as(out, s.column(n).as_ref(), i, is_json_text(f));
            }
            out.push('}');
        }
        DataType::List(f) => write_list(out, &a.as_list::<i32>().value(i), is_json_text(f)),
        DataType::LargeList(f) => write_list(out, &a.as_list::<i64>().value(i), is_json_text(f)),
        DataType::FixedSizeList(f, _) => {
            write_list(out, &a.as_fixed_size_list().value(i), is_json_text(f))
        }
        DataType::Map(..) => {
            let value_raw = match a.data_type() {
                DataType::Map(entry, _) => match entry.data_type() {
                    DataType::Struct(f) => f.get(1).is_some_and(|f| is_json_text(f)),
                    _ => false,
                },
                _ => false,
            };
            let entries = a.as_map().value(i);
            let keys = entries.column(0);
            let values = entries.column(1);
            out.push('{');
            for n in 0..entries.len() {
                if n > 0 {
                    out.push(',');
                }
                // JSON keys are always strings.
                if keys.is_null(n) {
                    write_json_str(out, "null");
                } else if matches!(keys.data_type(), DataType::Utf8) {
                    write_json_str(out, keys.as_string::<i32>().value(n));
                } else {
                    write_json_str(out, &cell_text(keys.as_ref(), n));
                }
                out.push(':');
                write_json_as(out, values.as_ref(), n, value_raw);
            }
            out.push('}');
        }
        _ => write_json_str(out, &scalar_text(a, i)),
    }
}

fn write_list(out: &mut String, items: &ArrayRef, raw: bool) {
    out.push('[');
    for n in 0..items.len() {
        if n > 0 {
            out.push(',');
        }
        write_json_as(out, items.as_ref(), n, raw);
    }
    out.push(']');
}
