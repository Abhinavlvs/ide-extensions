//! Column filters: which rows of a loaded batch pass a list of conditions.
//!
//! Every filter names a column, an operator and up to two values. Values arrive
//! as strings and are parsed once per filter by the column's Arrow type, so an
//! int64 above 2^53 compares exactly and a decimal compares by its scale. The
//! filters are combined with AND. A row whose cell is null never matches any
//! comparison (`NotEquals` and `NotContains` included), and neither does a NaN
//! float; only `IsNull` matches nulls.
//!
//! Operators by column type:
//! - text (Utf8, LargeUtf8) and every type shown as text (struct, list, map,
//!   binary as `0x` hex, time of day, dictionary, ...): `Contains`,
//!   `NotContains`, `Equals`, `NotEquals`, `StartsWith`, `EndsWith`, `IsNull`,
//!   `NotNull`, with the case-insensitive toggle (simple lower-casing of both
//!   sides, not full case folding: `ß` does not match `SS`). Nested and binary
//!   cells are matched against their full display text, never cut (see
//!   [`crate::render::render_for_filter`]).
//! - integers, floats, decimals, dates and timestamps: `Equals`, `NotEquals`,
//!   `Lt`, `Le`, `Gt`, `Ge`, `Between` (inclusive), `IsNull`, `NotNull`.
//! - booleans: `IsTrue`, `IsFalse`, `IsNull`, `NotNull`.
//!
//! Timestamps are ISO-8601 (`2024-01-31T10:00:00.123Z`, an offset such as
//! `+02:00`, a space instead of `T`, or a date alone). A value without a zone is
//! UTC, whatever the column's zone. Dates take `YYYY-MM-DD`.
//!
//! Rows are evaluated in chunks of [`CHUNK_ROWS`], and the cancel flag is
//! polled between chunks. Columns shown as text are rendered in windows of
//! [`RENDER_WINDOW_ROWS`] rows, never all at once. Columns are addressed by
//! name; with duplicate names the first one is used.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, BooleanArray, BooleanBufferBuilder,
    LargeStringArray, RecordBatch, Scalar, StringArray,
};
use arrow::compute::kernels::cmp::{eq, neq};
use arrow::compute::kernels::comparison::{contains, ends_with, starts_with};
use arrow::datatypes::{
    i256, DataType, Date32Type, Date64Type, Decimal128Type, Decimal256Type, Field, Float16Type,
    Float32Type, Float64Type, Int16Type, Int32Type, Int64Type, Int8Type, Schema, TimeUnit,
    TimestampMicrosecondType, TimestampMillisecondType, TimestampNanosecondType,
    TimestampSecondType, UInt16Type, UInt32Type, UInt64Type, UInt8Type,
};

use crate::error::ViewerError;
use crate::render::render_for_filter;

/// Rows evaluated between two polls of the cancel flag.
pub const CHUNK_ROWS: usize = 65_536;

/// Rows rendered at a time when a column is matched on its display text.
pub const RENDER_WINDOW_ROWS: usize = 1024;

/// A comparison between a cell and the filter value(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Text contains the value.
    Contains,
    /// Text does not contain the value (a null cell never matches).
    NotContains,
    /// Equal to the value.
    Equals,
    /// Different from the value (a null or NaN cell never matches).
    NotEquals,
    /// Text starts with the value.
    StartsWith,
    /// Text ends with the value.
    EndsWith,
    /// Less than the value.
    Lt,
    /// Less than or equal to the value.
    Le,
    /// Greater than the value.
    Gt,
    /// Greater than or equal to the value.
    Ge,
    /// Between `value` and `value2`, both inclusive.
    Between,
    /// The cell is null.
    IsNull,
    /// The cell is not null.
    NotNull,
    /// The boolean cell is true.
    IsTrue,
    /// The boolean cell is false.
    IsFalse,
}

impl Op {
    /// The operator named on the wire (lower-case snake case of the variant
    /// name, for example `not_contains`), or `None` for an unknown name.
    pub fn from_wire(s: &str) -> Option<Op> {
        Some(match s {
            "contains" => Op::Contains,
            "not_contains" => Op::NotContains,
            "equals" => Op::Equals,
            "not_equals" => Op::NotEquals,
            "starts_with" => Op::StartsWith,
            "ends_with" => Op::EndsWith,
            "lt" => Op::Lt,
            "le" => Op::Le,
            "gt" => Op::Gt,
            "ge" => Op::Ge,
            "between" => Op::Between,
            "is_null" => Op::IsNull,
            "not_null" => Op::NotNull,
            "is_true" => Op::IsTrue,
            "is_false" => Op::IsFalse,
            _ => return None,
        })
    }

    /// The wire name, the inverse of [`Op::from_wire`].
    pub fn wire_name(self) -> &'static str {
        match self {
            Op::Contains => "contains",
            Op::NotContains => "not_contains",
            Op::Equals => "equals",
            Op::NotEquals => "not_equals",
            Op::StartsWith => "starts_with",
            Op::EndsWith => "ends_with",
            Op::Lt => "lt",
            Op::Le => "le",
            Op::Gt => "gt",
            Op::Ge => "ge",
            Op::Between => "between",
            Op::IsNull => "is_null",
            Op::NotNull => "not_null",
            Op::IsTrue => "is_true",
            Op::IsFalse => "is_false",
        }
    }

    fn is_text_op(self) -> bool {
        matches!(
            self,
            Op::Contains
                | Op::NotContains
                | Op::Equals
                | Op::NotEquals
                | Op::StartsWith
                | Op::EndsWith
        )
    }
}

/// One condition on one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// Column name.
    pub column: String,
    /// The comparison.
    pub op: Op,
    /// First value; required by every operator except the null and boolean ones.
    pub value: Option<String>,
    /// Second value of `Between`.
    pub value2: Option<String>,
    /// Ignore case in the text operators.
    pub ignore_case: bool,
}

/// Rows of `data` that match every filter in `filters` (an empty list matches
/// every row). The result has one entry per row and no nulls. The cancel flag is
/// polled before each chunk of [`CHUNK_ROWS`] rows and gives
/// `ViewerError::Cancelled`. A missing column, an operator that does not suit
/// the column type and a value that does not parse for it are `ViewerError::Io`
/// with a message naming the column, the operator and the type.
pub fn evaluate(
    data: &RecordBatch,
    filters: &[Filter],
    cancel: &AtomicBool,
) -> Result<BooleanArray, ViewerError> {
    evaluate_with_hook(data, filters, cancel, &mut |_| {})
}

/// Counts the polls of the cancel flag and lets a test act between polls.
struct Poller<'a> {
    cancel: &'a AtomicBool,
    polls: usize,
    hook: &'a mut dyn FnMut(usize),
}

impl Poller<'_> {
    /// Calls the hook with the number of this poll, then checks the flag.
    fn poll(&mut self) -> Result<(), ViewerError> {
        self.polls += 1;
        (self.hook)(self.polls);
        if self.cancel.load(AtomicOrdering::Relaxed) {
            Err(ViewerError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// [`evaluate`] with a hook called with the running count of cancel polls just
/// before each one (one per chunk, and one per render window of a column shown
/// as text), so a test can set the flag at an exact point.
#[doc(hidden)]
pub fn evaluate_with_hook(
    data: &RecordBatch,
    filters: &[Filter],
    cancel: &AtomicBool,
    hook: &mut dyn FnMut(usize),
) -> Result<BooleanArray, ViewerError> {
    let mut poller = Poller {
        cancel,
        polls: 0,
        hook,
    };
    let prepared = filters
        .iter()
        .map(|f| prepare(data.schema().as_ref(), f))
        .collect::<Result<Vec<_>, _>>()?;
    let n = data.num_rows();
    let mut out = BooleanBufferBuilder::new(n);
    if prepared.is_empty() {
        out.append_n(n, true);
        return Ok(BooleanArray::new(out.finish(), None));
    }
    let mut start = 0;
    while start < n {
        poller.poll()?;
        let len = CHUNK_ROWS.min(n - start);
        let mut mask: Option<Vec<bool>> = None;
        for p in &prepared {
            let col = data.column(p.col).slice(start, len);
            let hits = eval_chunk(p, &col, &mut poller)?;
            mask = Some(match mask {
                None => hits,
                Some(mut m) => {
                    for (a, b) in m.iter_mut().zip(hits) {
                        *a = *a && b;
                    }
                    m
                }
            });
        }
        out.append_slice(&mask.unwrap_or_default());
        start += len;
    }
    Ok(BooleanArray::new(out.finish(), None))
}

// ---------------------------------------------------------------------------
// Preparation: validate the operator against the type and parse the values.
// ---------------------------------------------------------------------------

struct Prepared {
    col: usize,
    /// Column kind, to pick the typed loop.
    kind: Kind,
    /// Matching rule with the parsed values.
    rule: Rule,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    Decimal,
    /// Dates and timestamps, compared as nanoseconds since the epoch.
    Instant,
    /// Utf8 or LargeUtf8, matched directly.
    Text,
    /// Every other type, matched on its display text.
    Rendered,
}

enum Rule {
    IsNull,
    NotNull,
    Bool(bool),
    Text {
        op: Op,
        needle: String,
        ignore_case: bool,
    },
    Int {
        op: Op,
        a: i128,
        b: i128,
    },
    Float {
        op: Op,
        a: f64,
        b: f64,
    },
    Decimal {
        op: Op,
        a: Box<DecCmp>,
        b: Box<DecCmp>,
    },
    Instant {
        op: Op,
        a: i128,
        b: i128,
        /// Nanoseconds in one unit of the column.
        unit_ns: i128,
    },
}

fn kind_of(dt: &DataType) -> Kind {
    match dt {
        DataType::Boolean => Kind::Bool,
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64 => Kind::Int,
        DataType::Float16 | DataType::Float32 | DataType::Float64 => Kind::Float,
        DataType::Decimal128(..) | DataType::Decimal256(..) => Kind::Decimal,
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(..) => Kind::Instant,
        DataType::Utf8 | DataType::LargeUtf8 => Kind::Text,
        _ => Kind::Rendered,
    }
}

fn wrong_op(col: &str, op: Op, dt: &DataType) -> ViewerError {
    ViewerError::Io(format!(
        "operator {} does not apply to column '{col}' of type {dt}",
        op.wire_name()
    ))
}

fn missing_value(col: &str, op: Op, dt: &DataType) -> ViewerError {
    ViewerError::Io(format!(
        "operator {} on column '{col}' of type {dt} needs a value",
        op.wire_name()
    ))
}

fn bad_value(col: &str, op: Op, dt: &DataType, v: &str, what: &str) -> ViewerError {
    ViewerError::Io(format!(
        "operator {} on column '{col}' of type {dt}: '{v}' is not a valid {what}",
        op.wire_name()
    ))
}

fn prepare(schema: &Schema, f: &Filter) -> Result<Prepared, ViewerError> {
    let col = schema
        .index_of(&f.column)
        .map_err(|_| ViewerError::Io(format!("unknown column: {}", f.column)))?;
    let dt = schema.field(col).data_type();
    let kind = kind_of(dt);
    let name = f.column.as_str();
    let op = f.op;
    let text_like = matches!(kind, Kind::Text | Kind::Rendered);
    let ordered = matches!(
        kind,
        Kind::Int | Kind::Float | Kind::Decimal | Kind::Instant
    );
    let ok = match op {
        Op::IsNull | Op::NotNull => true,
        Op::IsTrue | Op::IsFalse => kind == Kind::Bool,
        // Equals and NotEquals suit text and ordered types alike.
        Op::Equals | Op::NotEquals => text_like || ordered,
        // Contains, StartsWith and the like need text.
        o if o.is_text_op() => text_like,
        // Lt, Le, Gt, Ge and Between need an ordering.
        _ => ordered,
    };
    if !ok {
        return Err(wrong_op(name, op, dt));
    }
    let need = |v: &Option<String>| -> Result<String, ViewerError> {
        v.clone().ok_or_else(|| missing_value(name, op, dt))
    };
    let rule = match op {
        Op::IsNull => Rule::IsNull,
        Op::NotNull => Rule::NotNull,
        Op::IsTrue => Rule::Bool(true),
        Op::IsFalse => Rule::Bool(false),
        _ if text_like => {
            let v = need(&f.value)?;
            Rule::Text {
                op,
                needle: if f.ignore_case { v.to_lowercase() } else { v },
                ignore_case: f.ignore_case,
            }
        }
        _ => {
            let a = need(&f.value)?;
            let b = if op == Op::Between {
                need(&f.value2)?
            } else {
                String::new()
            };
            let bad = |v: &str, what: &str| bad_value(name, op, dt, v, what);
            let parse2 = |p: &dyn Fn(&str) -> Option<()>, what: &str| -> Result<(), ViewerError> {
                p(&a).ok_or_else(|| bad(&a, what))?;
                if op == Op::Between {
                    p(&b).ok_or_else(|| bad(&b, what))?;
                }
                Ok(())
            };
            match (kind, dt) {
                (Kind::Int, _) => {
                    parse2(&|s| s.trim().parse::<i128>().ok().map(|_| ()), "integer")?;
                    let one = |s: &str| s.trim().parse::<i128>().unwrap_or(0);
                    Rule::Int {
                        op,
                        a: one(&a),
                        b: one(&b),
                    }
                }
                (Kind::Float, _) => {
                    let single = matches!(dt, DataType::Float16 | DataType::Float32);
                    let one = |s: &str| -> Option<f64> {
                        let s = s.trim();
                        if single {
                            s.parse::<f32>().ok().map(f64::from)
                        } else {
                            s.parse::<f64>().ok()
                        }
                    };
                    parse2(&|s| one(s).map(|_| ()), "number")?;
                    Rule::Float {
                        op,
                        a: one(&a).unwrap_or(f64::NAN),
                        b: one(&b).unwrap_or(f64::NAN),
                    }
                }
                (Kind::Decimal, _) => {
                    let scale = match dt {
                        DataType::Decimal128(_, s) | DataType::Decimal256(_, s) => i32::from(*s),
                        _ => 0,
                    };
                    parse2(&|s| parse_decimal(s).map(|_| ()), "decimal number")?;
                    let one = |s: &str| {
                        let (u, f) = parse_decimal(s).unwrap_or((i256::ZERO, 0));
                        Box::new(DecCmp::new(u, f, scale))
                    };
                    Rule::Decimal {
                        op,
                        a: one(&a),
                        b: one(&b),
                    }
                }
                _ => {
                    let date_only = matches!(dt, DataType::Date32 | DataType::Date64);
                    let what = if date_only {
                        "date (YYYY-MM-DD)"
                    } else {
                        "ISO-8601 timestamp"
                    };
                    parse2(&|s| parse_instant(s, date_only).map(|_| ()), what)?;
                    let one = |s: &str| parse_instant(s, date_only).unwrap_or(0);
                    let unit_ns: i128 = match dt {
                        DataType::Date32 => 86_400_000_000_000,
                        DataType::Date64 | DataType::Timestamp(TimeUnit::Millisecond, _) => {
                            1_000_000
                        }
                        DataType::Timestamp(TimeUnit::Second, _) => 1_000_000_000,
                        DataType::Timestamp(TimeUnit::Microsecond, _) => 1_000,
                        _ => 1,
                    };
                    Rule::Instant {
                        op,
                        a: one(&a),
                        b: one(&b),
                        unit_ns,
                    }
                }
            }
        }
    };
    Ok(Prepared { col, kind, rule })
}

// ---------------------------------------------------------------------------
// Evaluation of one chunk.
// ---------------------------------------------------------------------------

/// Applies a comparison operator given the ordering of the cell against the
/// first value and (lazily, for `Between`) against the second. `None` is an
/// unordered pair (NaN) and never matches.
fn test(op: Op, oa: Option<Ordering>, ob: impl FnOnce() -> Option<Ordering>) -> bool {
    let Some(oa) = oa else { return false };
    match op {
        Op::Equals => oa == Ordering::Equal,
        Op::NotEquals => oa != Ordering::Equal,
        Op::Lt => oa == Ordering::Less,
        Op::Le => oa != Ordering::Greater,
        Op::Gt => oa == Ordering::Greater,
        Op::Ge => oa != Ordering::Less,
        Op::Between => oa != Ordering::Less && ob().is_some_and(|o| o != Ordering::Greater),
        _ => false,
    }
}

/// Mask of the non-null values of a primitive array that `hit` accepts.
fn prim_mask<T: ArrowPrimitiveType>(a: &ArrayRef, hit: impl Fn(T::Native) -> bool) -> Vec<bool> {
    let p = a.as_primitive::<T>();
    (0..p.len())
        .map(|i| p.is_valid(i) && hit(p.value(i)))
        .collect()
}

fn eval_chunk(p: &Prepared, col: &ArrayRef, poller: &mut Poller) -> Result<Vec<bool>, ViewerError> {
    let n = col.len();
    let nulls = col.logical_nulls();
    let is_null = |i: usize| nulls.as_ref().is_some_and(|b| b.is_null(i));
    Ok(match &p.rule {
        Rule::IsNull => (0..n).map(is_null).collect(),
        Rule::NotNull => (0..n).map(|i| !is_null(i)).collect(),
        Rule::Bool(want) => {
            let b = col.as_boolean();
            (0..n)
                .map(|i| b.is_valid(i) && b.value(i) == *want)
                .collect()
        }
        Rule::Text {
            op,
            needle,
            ignore_case,
        } => match p.kind {
            Kind::Text => text_mask(col, *op, needle, *ignore_case)?,
            _ => rendered_mask(col, *op, needle, *ignore_case, poller)?,
        },
        Rule::Int { op, a, b } => {
            let (op, a, b) = (*op, *a, *b);
            let hit = |v: i128| test(op, Some(v.cmp(&a)), || Some(v.cmp(&b)));
            macro_rules! ints {
                ($($t:ty),*) => {
                    match col.data_type() {
                        $(dt if *dt == <$t as ArrowPrimitiveType>::DATA_TYPE =>
                            prim_mask::<$t>(col, |v| hit(v as i128)),)*
                        other => return Err(internal(other)),
                    }
                };
            }
            ints!(
                Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type,
                UInt64Type
            )
        }
        Rule::Float { op, a, b } => {
            let (op, a, b) = (*op, *a, *b);
            let hit = |v: f64| test(op, v.partial_cmp(&a), || v.partial_cmp(&b));
            match col.data_type() {
                DataType::Float16 => prim_mask::<Float16Type>(col, |v| hit(f64::from(v.to_f32()))),
                DataType::Float32 => prim_mask::<Float32Type>(col, |v| hit(f64::from(v))),
                DataType::Float64 => prim_mask::<Float64Type>(col, hit),
                other => return Err(internal(other)),
            }
        }
        Rule::Decimal { op, a, b } => {
            let op = *op;
            let hit = |v: i256| test(op, Some(a.cmp(v)), || Some(b.cmp(v)));
            match col.data_type() {
                DataType::Decimal128(..) => {
                    prim_mask::<Decimal128Type>(col, |v| hit(i256::from_i128(v)))
                }
                DataType::Decimal256(..) => prim_mask::<Decimal256Type>(col, hit),
                other => return Err(internal(other)),
            }
        }
        Rule::Instant { op, a, b, unit_ns } => {
            let (op, a, b, u) = (*op, *a, *b, *unit_ns);
            let hit = |v: i128| {
                let ns = v * u;
                test(op, Some(ns.cmp(&a)), || Some(ns.cmp(&b)))
            };
            match col.data_type() {
                DataType::Date32 => prim_mask::<Date32Type>(col, |v| hit(i128::from(v))),
                DataType::Date64 => prim_mask::<Date64Type>(col, |v| hit(i128::from(v))),
                DataType::Timestamp(TimeUnit::Second, _) => {
                    prim_mask::<TimestampSecondType>(col, |v| hit(i128::from(v)))
                }
                DataType::Timestamp(TimeUnit::Millisecond, _) => {
                    prim_mask::<TimestampMillisecondType>(col, |v| hit(i128::from(v)))
                }
                DataType::Timestamp(TimeUnit::Microsecond, _) => {
                    prim_mask::<TimestampMicrosecondType>(col, |v| hit(i128::from(v)))
                }
                DataType::Timestamp(TimeUnit::Nanosecond, _) => {
                    prim_mask::<TimestampNanosecondType>(col, |v| hit(i128::from(v)))
                }
                other => return Err(internal(other)),
            }
        }
    })
}

fn internal(dt: &DataType) -> ViewerError {
    ViewerError::Io(format!("filter: unexpected column type {dt}"))
}

/// Text operators on a Utf8 or LargeUtf8 chunk. Case-sensitive matching goes
/// through the Arrow string kernels; ignoring case lowers both sides.
fn text_mask(
    col: &ArrayRef,
    op: Op,
    needle: &str,
    ignore_case: bool,
) -> Result<Vec<bool>, ViewerError> {
    let n = col.len();
    if ignore_case {
        let ascii_needle = needle.is_ascii();
        let cell = |i: usize| -> Option<&str> {
            match col.data_type() {
                DataType::Utf8 => {
                    let a = col.as_string::<i32>();
                    a.is_valid(i).then(|| a.value(i))
                }
                _ => {
                    let a = col.as_string::<i64>();
                    a.is_valid(i).then(|| a.value(i))
                }
            }
        };
        return Ok((0..n)
            .map(|i| {
                cell(i).is_some_and(|s| {
                    if ascii_needle && s.is_ascii() {
                        ascii_ci_hit(op, s, needle)
                    } else {
                        text_hit(op, &s.to_lowercase(), needle)
                    }
                })
            })
            .collect());
    }
    let k = |e: arrow::error::ArrowError| ViewerError::Io(e.to_string());
    let scalar: Box<dyn arrow::array::Datum> = match col.data_type() {
        DataType::Utf8 => Box::new(Scalar::new(StringArray::from(vec![needle]))),
        _ => Box::new(Scalar::new(LargeStringArray::from(vec![needle]))),
    };
    let d = scalar.as_ref();
    let hits = match op {
        Op::Contains | Op::NotContains => contains(col, d),
        Op::Equals => eq(col, d),
        Op::NotEquals => neq(col, d),
        Op::StartsWith => starts_with(col, d),
        Op::EndsWith => ends_with(col, d),
        _ => unreachable!("prepare admits only text operators here"),
    }
    .map_err(k)?;
    let negate = op == Op::NotContains;
    Ok((0..n)
        .map(|i| hits.is_valid(i) && hits.value(i) != negate)
        .collect())
}

/// Case-insensitive text operator on an ASCII cell and an ASCII needle that is
/// already lower case; no allocation. Gives what `text_hit` gives on the
/// lower-cased cell.
fn ascii_ci_hit(op: Op, cell: &str, needle: &str) -> bool {
    let (c, n) = (cell.as_bytes(), needle.as_bytes());
    let starts = c.len() >= n.len() && c[..n.len()].eq_ignore_ascii_case(n);
    let ends = c.len() >= n.len() && c[c.len() - n.len()..].eq_ignore_ascii_case(n);
    let has = n.is_empty() || c.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    match op {
        Op::Contains => has,
        Op::NotContains => !has,
        Op::Equals => c.eq_ignore_ascii_case(n),
        Op::NotEquals => !c.eq_ignore_ascii_case(n),
        Op::StartsWith => starts,
        Op::EndsWith => ends,
        _ => false,
    }
}

/// Text operator on one already lowered or exact cell.
fn text_hit(op: Op, cell: &str, needle: &str) -> bool {
    match op {
        Op::Contains => cell.contains(needle),
        Op::NotContains => !cell.contains(needle),
        Op::Equals => cell == needle,
        Op::NotEquals => cell != needle,
        Op::StartsWith => cell.starts_with(needle),
        Op::EndsWith => cell.ends_with(needle),
        _ => false,
    }
}

/// Text operators on the display text of a chunk, rendered in windows.
fn rendered_mask(
    col: &ArrayRef,
    op: Op,
    needle: &str,
    ignore_case: bool,
    poller: &mut Poller,
) -> Result<Vec<bool>, ViewerError> {
    let schema = Arc::new(Schema::new(vec![Field::new(
        "c",
        col.data_type().clone(),
        true,
    )]));
    let mut out = Vec::with_capacity(col.len());
    let mut start = 0;
    while start < col.len() {
        poller.poll()?;
        let len = RENDER_WINDOW_ROWS.min(col.len() - start);
        let window = RecordBatch::try_new(schema.clone(), vec![col.slice(start, len)])
            .map_err(|e| ViewerError::Io(e.to_string()))?;
        let rendered = render_for_filter(&window);
        let text = rendered
            .column(0)
            .as_string_opt::<i32>()
            .ok_or_else(|| internal(rendered.column(0).data_type()))?;
        let mask = text_mask_of(text, op, needle, ignore_case)?;
        out.extend(mask);
        start += len;
    }
    Ok(out)
}

fn text_mask_of(
    text: &StringArray,
    op: Op,
    needle: &str,
    ignore_case: bool,
) -> Result<Vec<bool>, ViewerError> {
    let arr: ArrayRef = Arc::new(text.clone());
    text_mask(&arr, op, needle, ignore_case)
}

// ---------------------------------------------------------------------------
// Decimals.
// ---------------------------------------------------------------------------

/// A decimal filter value, ready to compare with a column's unscaled values.
struct DecCmp {
    u: i256,
    /// Column unscaled values are multiplied by this before the comparison
    /// (`Some(1)` when the value is rescaled instead); `None` means the
    /// factor itself overflows, so any non-zero column value is huge.
    col_factor: Option<i256>,
    /// The value scaled to the column's scale (`None`: too large to hold,
    /// with the sign in `u`), when the column has at least as many decimals.
    val_scaled: Option<Option<i256>>,
}

/// A value the comparison saw: exact, or too large to hold (sign kept).
#[derive(Clone, Copy)]
enum Wide {
    Fit(i256),
    Over(Ordering),
}

fn pow10(n: i32) -> Option<i256> {
    let ten = i256::from_i128(10);
    let mut r = i256::ONE;
    for _ in 0..n {
        r = r.checked_mul(ten)?;
    }
    Some(r)
}

impl DecCmp {
    /// `u` with `f` decimals compared with a column of `scale` decimals.
    fn new(u: i256, f: i32, scale: i32) -> DecCmp {
        if scale >= f {
            let v = pow10(scale - f).and_then(|m| u.checked_mul(m));
            DecCmp {
                u,
                col_factor: None,
                val_scaled: Some(v),
            }
        } else {
            DecCmp {
                u,
                col_factor: pow10(f - scale),
                val_scaled: None,
            }
        }
    }

    /// Ordering of the column's unscaled `x` against this value.
    fn cmp(&self, x: i256) -> Ordering {
        let sign = |v: i256| {
            if v < i256::ZERO {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        };
        let (l, r) = match self.val_scaled {
            Some(v) => (
                Wide::Fit(x),
                match v {
                    Some(v) => Wide::Fit(v),
                    // The value is too large for the column's scale: it
                    // dominates every column value, with its own sign.
                    None => Wide::Over(sign(self.u)),
                },
            ),
            None => (
                match self.col_factor {
                    Some(m) => match x.checked_mul(m) {
                        Some(v) => Wide::Fit(v),
                        None => Wide::Over(sign(x)),
                    },
                    None if x == i256::ZERO => Wide::Fit(x),
                    None => Wide::Over(sign(x)),
                },
                Wide::Fit(self.u),
            ),
        };
        match (l, r) {
            (Wide::Fit(a), Wide::Fit(b)) => a.cmp(&b),
            (Wide::Over(o), _) => o,
            (_, Wide::Over(o)) => o.reverse(),
        }
    }
}

/// Unscaled integer and number of decimals of a plain decimal number such as
/// `-12.50` (no exponent). Trailing zeros of the fraction are dropped.
fn parse_decimal(s: &str) -> Option<(i256, i32)> {
    let s = s.trim();
    let (neg, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, raw_frac) = body.split_once('.').unwrap_or((body, ""));
    if int.is_empty() && raw_frac.is_empty() {
        return None;
    }
    let frac = raw_frac.trim_end_matches('0');
    if !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = format!("{int}{frac}");
    let digits = digits.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let u = i256::from_string(digits)?;
    let u = if neg { u.checked_neg()? } else { u };
    Some((u, i32::try_from(frac.len()).ok()?))
}

// ---------------------------------------------------------------------------
// Dates and timestamps.
// ---------------------------------------------------------------------------

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Reads exactly `n` ASCII digits at `*i`.
fn digits(b: &[u8], i: &mut usize, n: usize) -> Option<i64> {
    let part = b.get(*i..*i + n)?;
    if !part.iter().all(u8::is_ascii_digit) {
        return None;
    }
    *i += n;
    Some(part.iter().fold(0, |acc, d| acc * 10 + i64::from(d - b'0')))
}

/// Nanoseconds since the epoch of an ISO-8601 date or timestamp; a value
/// without a zone is UTC. With `date_only` only `YYYY-MM-DD` is accepted.
fn parse_instant(s: &str, date_only: bool) -> Option<i128> {
    let b = s.trim().as_bytes();
    let mut i = 0;
    let year_len = b.iter().position(|&c| c == b'-')?;
    if !(4..=6).contains(&year_len) {
        return None;
    }
    let y = digits(b, &mut i, year_len)?;
    (*b.get(i)? == b'-').then_some(())?;
    i += 1;
    let m = digits(b, &mut i, 2)?;
    (*b.get(i)? == b'-').then_some(())?;
    i += 1;
    let d = digits(b, &mut i, 2)?;
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    let mut secs = days_from_civil(y, m, d) * 86_400;
    let mut frac_ns: i64 = 0;
    if i < b.len() {
        if date_only || !matches!(b[i], b'T' | b't' | b' ') {
            return None;
        }
        i += 1;
        let hh = digits(b, &mut i, 2)?;
        (*b.get(i)? == b':').then_some(())?;
        i += 1;
        let mm = digits(b, &mut i, 2)?;
        let mut ss = 0;
        if b.get(i) == Some(&b':') {
            i += 1;
            ss = digits(b, &mut i, 2)?;
            if b.get(i) == Some(&b'.') {
                i += 1;
                let start = i;
                while b.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let len = i - start;
                if len == 0 {
                    return None;
                }
                // Digits past nanoseconds are cut off.
                let len = len.min(9);
                let mut v = 0i64;
                for k in 0..9 {
                    v = v * 10
                        + b.get(start + k)
                            .filter(|_| k < len)
                            .map_or(0, |d| i64::from(d - b'0'));
                }
                frac_ns = v;
            }
        }
        if hh > 23 || mm > 59 || ss > 59 {
            return None;
        }
        secs += hh * 3600 + mm * 60 + ss;
        match b.get(i) {
            None => {}
            Some(b'Z' | b'z') => i += 1,
            Some(&sign @ (b'+' | b'-')) => {
                i += 1;
                let oh = digits(b, &mut i, 2)?;
                let mut om = 0;
                if b.get(i) == Some(&b':') {
                    i += 1;
                    om = digits(b, &mut i, 2)?;
                } else if i < b.len() {
                    om = digits(b, &mut i, 2)?;
                }
                if oh > 23 || om > 59 {
                    return None;
                }
                let off = oh * 3600 + om * 60;
                secs -= if sign == b'+' { off } else { -off };
            }
            _ => return None,
        }
        if i != b.len() {
            return None;
        }
    }
    Some(i128::from(secs) * 1_000_000_000 + i128::from(frac_ns))
}
