//! Avro reader: sequential decode through `apache-avro`, converted to Arrow.
//!
//! The Avro schema is mapped once to a `Node` tree. That tree gives both the
//! Arrow `DataType` of each column and the code that builds its array.
//! Enums and UUIDs become Utf8. A union of `null` and one type becomes that
//! type, nullable. Any other union (and a recursive type) becomes Utf8 holding
//! the value as JSON-like text, so `render_for_display` shows it as is.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use apache_avro::schema::Schema as AvroSchema;
use apache_avro::types::Value;
use apache_avro::Reader;
use arrow::array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array,
    Int32Array, Int64Array, ListArray, MapArray, NullArray, RecordBatch, StringArray, StructArray,
    Time32MillisecondArray, Time64MicrosecondArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray,
};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{DataType, Field, Fields, Schema, SchemaRef, TimeUnit};

use crate::error::ViewerError;
use crate::limits::{AVRO_DECODE_DEPTH, MAX_AVRO_SCHEMA_DEPTH, MAX_SCHEMA_NODES};
use crate::reader::FormatReader;
use crate::render::{hex_of, write_json_str};

type AvroFile = Reader<'static, BufReader<File>>;

/// Arrow decimals hold at most 38 digits.
const MAX_DECIMAL_PRECISION: usize = 38;

/// Avro reader: decodes records in file order and converts them to Arrow.
pub struct AvroReader {
    path: PathBuf,
    node: Node,
    schema: SchemaRef,
    total_rows: Option<u64>,
    /// Open decoder and the number of records it has already produced.
    cursor: Option<(AvroFile, u64)>,
}

// ---------------------------------------------------------------------------
// Errors

fn map_avro_err(e: apache_avro::Error) -> ViewerError {
    use apache_avro::error::Details;
    let text = e.to_string();
    // The library's own message names its limit; say what it means here.
    if text.contains("recursion depth") {
        return ViewerError::Corrupt(format!(
            "nesting too deep: a value nests more than {AVRO_DECODE_DEPTH} levels (limit {AVRO_DECODE_DEPTH})"
        ));
    }
    if let Details::CodecNotSupported(c) = e.details() {
        return ViewerError::UnsupportedCodec(format!(
            "avro codec '{c}'; only null, deflate and snappy are supported"
        ));
    }
    let io =
        std::error::Error::source(e.details()).and_then(|s| s.downcast_ref::<std::io::Error>());
    match io {
        // A file that ends early is damaged, not unreadable.
        Some(io) if io.kind() != std::io::ErrorKind::UnexpectedEof => ViewerError::Io(text),
        _ => ViewerError::Corrupt(text),
    }
}

fn map_io_err(e: std::io::Error) -> ViewerError {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        ViewerError::Corrupt(format!("avro file is truncated: {e}"))
    } else {
        ViewerError::Io(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Avro schema -> Node

/// Running size and depth of a schema expansion (see `Node::from_schema`).
#[derive(Default)]
struct Expansion {
    nodes: usize,
    depth: usize,
}

impl Expansion {
    /// Counts one more node and one more level, or fails past a limit.
    fn enter(&mut self) -> Result<(), ViewerError> {
        self.nodes += 1;
        self.depth += 1;
        if self.nodes > MAX_SCHEMA_NODES {
            return Err(ViewerError::Corrupt(format!(
                "avro schema is too large: its named types expand to more than {MAX_SCHEMA_NODES} nodes (limit {MAX_SCHEMA_NODES})"
            )));
        }
        if self.depth > MAX_AVRO_SCHEMA_DEPTH {
            return Err(ViewerError::Corrupt(format!(
                "nesting too deep: the avro schema nests more than {MAX_AVRO_SCHEMA_DEPTH} levels (limit {MAX_AVRO_SCHEMA_DEPTH})"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum Node {
    Null,
    Bool,
    Int,
    Long,
    Float,
    Double,
    Str,
    Bytes,
    Decimal {
        precision: u8,
        scale: i8,
    },
    Date,
    TimeMillis,
    TimeMicros,
    Timestamp {
        unit: TimeUnit,
        utc: bool,
    },
    Struct(Vec<(String, Node)>),
    List(Box<Node>),
    Map(Box<Node>),
    /// Union of null and one other type.
    Nullable(Box<Node>),
    /// Value kept as JSON-like text.
    Json,
}

impl Node {
    /// Builds the node tree of `s`. Named types are expanded inline at every
    /// reference, so a small schema can describe a tree of exponential size
    /// (each of N records naming the one before it twice gives 2^N nodes) or
    /// a chain thousands deep. `ctx` bounds both, and the call fails with
    /// `Corrupt` past either limit.
    fn from_schema(
        s: &AvroSchema,
        names: &HashMap<String, &AvroSchema>,
        active: &mut HashSet<String>,
        ctx: &mut Expansion,
    ) -> Result<Node, ViewerError> {
        ctx.enter()?;
        let node = Self::expand(s, names, active, ctx);
        ctx.depth -= 1;
        node
    }

    fn expand(
        s: &AvroSchema,
        names: &HashMap<String, &AvroSchema>,
        active: &mut HashSet<String>,
        ctx: &mut Expansion,
    ) -> Result<Node, ViewerError> {
        Ok(match s {
            AvroSchema::Null => Node::Null,
            AvroSchema::Boolean => Node::Bool,
            AvroSchema::Int => Node::Int,
            AvroSchema::Long => Node::Long,
            AvroSchema::Float => Node::Float,
            AvroSchema::Double => Node::Double,
            AvroSchema::String | AvroSchema::Uuid(_) | AvroSchema::Enum(_) => Node::Str,
            AvroSchema::Bytes | AvroSchema::Fixed(_) => Node::Bytes,
            AvroSchema::Decimal(d) => {
                if d.precision.get() <= MAX_DECIMAL_PRECISION && d.scale <= d.precision.get() {
                    Node::Decimal {
                        precision: d.precision.get() as u8,
                        scale: d.scale as i8,
                    }
                } else {
                    Node::Json
                }
            }
            AvroSchema::Date => Node::Date,
            AvroSchema::TimeMillis => Node::TimeMillis,
            AvroSchema::TimeMicros => Node::TimeMicros,
            AvroSchema::TimestampMillis => Node::Timestamp {
                unit: TimeUnit::Millisecond,
                utc: true,
            },
            AvroSchema::TimestampMicros => Node::Timestamp {
                unit: TimeUnit::Microsecond,
                utc: true,
            },
            AvroSchema::TimestampNanos => Node::Timestamp {
                unit: TimeUnit::Nanosecond,
                utc: true,
            },
            AvroSchema::LocalTimestampMillis => Node::Timestamp {
                unit: TimeUnit::Millisecond,
                utc: false,
            },
            AvroSchema::LocalTimestampMicros => Node::Timestamp {
                unit: TimeUnit::Microsecond,
                utc: false,
            },
            AvroSchema::LocalTimestampNanos => Node::Timestamp {
                unit: TimeUnit::Nanosecond,
                utc: false,
            },
            AvroSchema::BigDecimal | AvroSchema::Duration(_) => Node::Json,
            AvroSchema::Array(a) => {
                Node::List(Box::new(Node::from_schema(&a.items, names, active, ctx)?))
            }
            AvroSchema::Map(m) => {
                Node::Map(Box::new(Node::from_schema(&m.types, names, active, ctx)?))
            }
            AvroSchema::Union(u) => {
                let non_null: Vec<&AvroSchema> = u
                    .variants()
                    .iter()
                    .filter(|v| !matches!(v, AvroSchema::Null))
                    .collect();
                let has_null = non_null.len() != u.variants().len();
                match (has_null, non_null.as_slice()) {
                    (true, [one]) => {
                        Node::Nullable(Box::new(Node::from_schema(one, names, active, ctx)?))
                    }
                    (false, [one]) => Node::from_schema(one, names, active, ctx)?,
                    (true, []) => Node::Null,
                    _ => Node::Json,
                }
            }
            AvroSchema::Record(r) => {
                let full = r.name.fullname(None);
                if !active.insert(full.clone()) {
                    return Ok(Node::Json);
                }
                let mut fields = Vec::with_capacity(r.fields.len());
                for f in &r.fields {
                    let child = Node::from_schema(&f.schema, names, active, ctx)?;
                    fields.push((f.name.clone(), child));
                }
                active.remove(&full);
                Node::Struct(fields)
            }
            AvroSchema::Ref { name } => match names.get(&name.fullname(None)) {
                Some(target) => Node::from_schema(target, names, active, ctx)?,
                None => Node::Json,
            },
        })
    }

    fn is_json_text(&self) -> bool {
        match self {
            Node::Json => true,
            Node::Nullable(inner) => inner.is_json_text(),
            _ => false,
        }
    }

    fn nullable(&self) -> bool {
        matches!(self, Node::Null | Node::Nullable(_) | Node::Json)
    }

    fn data_type(&self) -> DataType {
        match self {
            Node::Null => DataType::Null,
            Node::Bool => DataType::Boolean,
            Node::Int => DataType::Int32,
            Node::Long => DataType::Int64,
            Node::Float => DataType::Float32,
            Node::Double => DataType::Float64,
            Node::Str | Node::Json => DataType::Utf8,
            Node::Bytes => DataType::Binary,
            Node::Decimal { precision, scale } => DataType::Decimal128(*precision, *scale),
            Node::Date => DataType::Date32,
            Node::TimeMillis => DataType::Time32(TimeUnit::Millisecond),
            Node::TimeMicros => DataType::Time64(TimeUnit::Microsecond),
            Node::Timestamp { unit, utc } => {
                DataType::Timestamp(*unit, utc.then(|| Arc::from("+00:00")))
            }
            Node::Struct(fields) => DataType::Struct(struct_fields(fields)),
            Node::List(item) => DataType::List(Arc::new(node_field("item", item))),
            Node::Map(value) => DataType::Map(map_entries_field(value), false),
            Node::Nullable(inner) => inner.data_type(),
        }
    }
}

/// A nullable field for `node`. Text that already is JSON (unions, recursive
/// types) is marked so `render` embeds it as is inside a struct, list or map
/// instead of quoting it a second time.
fn node_field(name: &str, node: &Node) -> Field {
    let f = Field::new(name, node.data_type(), true);
    if node.is_json_text() {
        f.with_metadata(HashMap::from([(
            crate::render::JSON_TEXT_KEY.to_string(),
            "true".to_string(),
        )]))
    } else {
        f
    }
}

fn struct_fields(fields: &[(String, Node)]) -> Fields {
    fields.iter().map(|(n, node)| node_field(n, node)).collect()
}

fn map_entries_field(value: &Node) -> Arc<Field> {
    Arc::new(Field::new(
        "entries",
        DataType::Struct(Fields::from(vec![
            Field::new("key", DataType::Utf8, false),
            node_field("value", value),
        ])),
        false,
    ))
}

fn collect_names<'a>(s: &'a AvroSchema, out: &mut HashMap<String, &'a AvroSchema>) {
    match s {
        AvroSchema::Record(r) => {
            out.insert(r.name.fullname(None), s);
            r.fields.iter().for_each(|f| collect_names(&f.schema, out));
        }
        AvroSchema::Enum(e) => {
            out.insert(e.name.fullname(None), s);
        }
        AvroSchema::Fixed(f) => {
            out.insert(f.name.fullname(None), s);
        }
        AvroSchema::Array(a) => collect_names(&a.items, out),
        AvroSchema::Map(m) => collect_names(&m.types, out),
        AvroSchema::Union(u) => u.variants().iter().for_each(|v| collect_names(v, out)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Values -> Arrow arrays

static NULL: Value = Value::Null;

fn bad(expected: &str, got: &Value) -> ViewerError {
    ViewerError::Corrupt(format!(
        "avro value does not match schema: expected {expected}, got {got:?}"
    ))
}

fn peel(v: &Value) -> &Value {
    let mut v = v;
    while let Value::Union(_, inner) = v {
        v = inner;
    }
    v
}

fn int_of(v: &Value) -> Result<i64, ViewerError> {
    match v {
        Value::Int(n) | Value::Date(n) | Value::TimeMillis(n) => Ok(i64::from(*n)),
        Value::Long(n)
        | Value::TimeMicros(n)
        | Value::TimestampMillis(n)
        | Value::TimestampMicros(n)
        | Value::TimestampNanos(n)
        | Value::LocalTimestampMillis(n)
        | Value::LocalTimestampMicros(n)
        | Value::LocalTimestampNanos(n) => Ok(*n),
        other => Err(bad("integer", other)),
    }
}

fn i32_of(v: &Value) -> Result<i32, ViewerError> {
    i32::try_from(int_of(v)?).map_err(|_| bad("32-bit integer", v))
}

fn decimal_of(v: &Value) -> Result<i128, ViewerError> {
    let Value::Decimal(d) = v else {
        return Err(bad("decimal", v));
    };
    let bytes = Vec::<u8>::try_from(d).map_err(|e| ViewerError::Corrupt(e.to_string()))?;
    if bytes.is_empty() || bytes.len() > 16 {
        return Err(bad("decimal of at most 16 bytes", v));
    }
    let fill = if bytes[0] & 0x80 != 0 { 0xFF } else { 0x00 };
    let mut full = [fill; 16];
    full[16 - bytes.len()..].copy_from_slice(&bytes);
    Ok(i128::from_be_bytes(full))
}

fn map_opt<'a, T>(
    vals: &[&'a Value],
    f: impl Fn(&'a Value) -> Result<T, ViewerError>,
) -> Result<Vec<Option<T>>, ViewerError> {
    vals.iter()
        .map(|v| {
            if matches!(v, Value::Null) {
                Ok(None)
            } else {
                f(v).map(Some)
            }
        })
        .collect()
}

fn nulls_of(vals: &[&Value]) -> Option<NullBuffer> {
    if vals.iter().any(|v| matches!(v, Value::Null)) {
        Some(NullBuffer::from_iter(
            vals.iter().map(|v| !matches!(v, Value::Null)),
        ))
    } else {
        None
    }
}

fn offsets_of(lens: &[usize]) -> OffsetBuffer<i32> {
    OffsetBuffer::<i32>::from_lengths(lens.iter().copied())
}

fn build(node: &Node, raw: &[&Value]) -> Result<ArrayRef, ViewerError> {
    let vals: Vec<&Value> = raw.iter().map(|v| peel(v)).collect();
    let vals = vals.as_slice();
    Ok(match node {
        Node::Null => Arc::new(NullArray::new(vals.len())),
        Node::Nullable(inner) => return build(inner, vals),
        Node::Bool => Arc::new(BooleanArray::from(map_opt(vals, |v| match v {
            Value::Boolean(b) => Ok(*b),
            o => Err(bad("boolean", o)),
        })?)),
        Node::Int => Arc::new(Int32Array::from(map_opt(vals, i32_of)?)),
        Node::Long => Arc::new(Int64Array::from(map_opt(vals, int_of)?)),
        Node::Float => Arc::new(Float32Array::from(map_opt(vals, |v| match v {
            Value::Float(f) => Ok(*f),
            Value::Int(n) => Ok(*n as f32),
            Value::Long(n) => Ok(*n as f32),
            o => Err(bad("float", o)),
        })?)),
        Node::Double => Arc::new(Float64Array::from(map_opt(vals, |v| match v {
            Value::Double(f) => Ok(*f),
            Value::Float(f) => Ok(f64::from(*f)),
            Value::Int(n) => Ok(f64::from(*n)),
            Value::Long(n) => Ok(*n as f64),
            o => Err(bad("double", o)),
        })?)),
        Node::Str => Arc::new(StringArray::from(map_opt(vals, |v| match v {
            Value::String(s) | Value::Enum(_, s) => Ok(s.clone()),
            Value::Uuid(u) => Ok(u.to_string()),
            o => Err(bad("string", o)),
        })?)),
        Node::Json => Arc::new(StringArray::from(map_opt(vals, |v| Ok(json_text(v)))?)),
        Node::Bytes => {
            let items = map_opt(vals, |v| match v {
                Value::Bytes(b) | Value::Fixed(_, b) => Ok(b.as_slice()),
                o => Err(bad("bytes", o)),
            })?;
            Arc::new(BinaryArray::from(items))
        }
        Node::Decimal { precision, scale } => Arc::new(
            Decimal128Array::from(map_opt(vals, decimal_of)?)
                .with_precision_and_scale(*precision, *scale)
                .map_err(|e| ViewerError::Corrupt(e.to_string()))?,
        ),
        Node::Date => Arc::new(Date32Array::from(map_opt(vals, i32_of)?)),
        Node::TimeMillis => Arc::new(Time32MillisecondArray::from(map_opt(vals, i32_of)?)),
        Node::TimeMicros => Arc::new(Time64MicrosecondArray::from(map_opt(vals, int_of)?)),
        Node::Timestamp { unit, utc } => {
            let items = map_opt(vals, int_of)?;
            let tz = utc.then_some("+00:00");
            match unit {
                TimeUnit::Millisecond => {
                    Arc::new(TimestampMillisecondArray::from(items).with_timezone_opt(tz))
                }
                TimeUnit::Microsecond => {
                    Arc::new(TimestampMicrosecondArray::from(items).with_timezone_opt(tz))
                }
                _ => Arc::new(TimestampNanosecondArray::from(items).with_timezone_opt(tz)),
            }
        }
        Node::Struct(fields) => build_struct(fields, vals)?,
        Node::List(item) => build_list(item, vals)?,
        Node::Map(value) => build_map(value, vals)?,
    })
}

/// A struct column from record values (`null` is a null struct).
fn build_struct(fields: &[(String, Node)], vals: &[&Value]) -> Result<ArrayRef, ViewerError> {
    let mut children = Vec::with_capacity(fields.len());
    for (idx, (_, child)) in fields.iter().enumerate() {
        let col: Vec<&Value> = vals
            .iter()
            .map(|v| match v {
                Value::Record(fs) => fs.get(idx).map_or(&NULL, |(_, v)| v),
                _ => &NULL,
            })
            .collect();
        children.push(build(child, &col)?);
    }
    for v in vals {
        if !matches!(v, Value::Record(_) | Value::Null) {
            return Err(bad("record", v));
        }
    }
    let nulls = nulls_of(vals);
    let out: ArrayRef = if fields.is_empty() {
        Arc::new(StructArray::new_empty_fields(vals.len(), nulls))
    } else {
        Arc::new(
            StructArray::try_new(struct_fields(fields), children, nulls)
                .map_err(|e| ViewerError::Corrupt(e.to_string()))?,
        )
    };
    Ok(out)
}

/// A list column from array values (`null` is an empty list with a null slot).
fn build_list(item: &Node, vals: &[&Value]) -> Result<ArrayRef, ViewerError> {
    let mut lens = Vec::with_capacity(vals.len());
    let mut flat: Vec<&Value> = Vec::new();
    for v in vals {
        match v {
            Value::Array(items) => {
                lens.push(items.len());
                flat.extend(items.iter());
            }
            Value::Null => lens.push(0),
            o => return Err(bad("array", o)),
        }
    }
    let values = build(item, &flat)?;
    let list = ListArray::try_new(
        Arc::new(node_field("item", item)),
        offsets_of(&lens),
        values,
        nulls_of(vals),
    )
    .map_err(|e| ViewerError::Corrupt(e.to_string()))?;
    Ok(Arc::new(list))
}

/// A map column from map values, entries sorted by key.
fn build_map(value: &Node, vals: &[&Value]) -> Result<ArrayRef, ViewerError> {
    let mut lens = Vec::with_capacity(vals.len());
    let mut keys: Vec<&str> = Vec::new();
    let mut flat: Vec<&Value> = Vec::new();
    for v in vals {
        match v {
            Value::Map(m) => {
                // HashMap order is random; sort so output is stable.
                let mut entries: Vec<_> = m.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                lens.push(entries.len());
                for (k, val) in entries {
                    keys.push(k);
                    flat.push(val);
                }
            }
            Value::Null => lens.push(0),
            o => return Err(bad("map", o)),
        }
    }
    let entries = StructArray::try_new(
        match map_entries_field(value).data_type() {
            DataType::Struct(f) => f.clone(),
            _ => unreachable!("entries field is a struct"),
        },
        vec![
            Arc::new(StringArray::from(keys)) as ArrayRef,
            build(value, &flat)?,
        ],
        None,
    )
    .map_err(|e| ViewerError::Corrupt(e.to_string()))?;
    let map = MapArray::try_new(
        map_entries_field(value),
        offsets_of(&lens),
        entries,
        nulls_of(vals),
        false,
    )
    .map_err(|e| ViewerError::Corrupt(e.to_string()))?;
    Ok(Arc::new(map))
}

// ---------------------------------------------------------------------------
// JSON-like text of a raw Avro value (non-null unions, recursive types)

fn json_float(out: &mut String, f: f64) {
    if f.is_finite() {
        out.push_str(&f.to_string());
    } else {
        write_json_str(out, &f.to_string());
    }
}

fn json_into(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(n) | Value::Date(n) | Value::TimeMillis(n) => out.push_str(&n.to_string()),
        Value::Long(n)
        | Value::TimeMicros(n)
        | Value::TimestampMillis(n)
        | Value::TimestampMicros(n)
        | Value::TimestampNanos(n)
        | Value::LocalTimestampMillis(n)
        | Value::LocalTimestampMicros(n)
        | Value::LocalTimestampNanos(n) => out.push_str(&n.to_string()),
        Value::Float(f) => json_float(out, f64::from(*f)),
        Value::Double(f) => json_float(out, *f),
        Value::String(s) | Value::Enum(_, s) => write_json_str(out, s),
        Value::Uuid(u) => write_json_str(out, &u.to_string()),
        Value::Bytes(b) | Value::Fixed(_, b) => write_json_str(out, &hex_of(b)),
        Value::Union(_, inner) => json_into(out, inner),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_into(out, item);
            }
            out.push(']');
        }
        Value::Map(m) => {
            let mut entries: Vec<_> = m.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_str(out, k);
                out.push(':');
                json_into(out, val);
            }
            out.push('}');
        }
        Value::Record(fields) => {
            out.push('{');
            for (i, (k, val)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_str(out, k);
                out.push(':');
                json_into(out, val);
            }
            out.push('}');
        }
        Value::Decimal(d) => match Vec::<u8>::try_from(d) {
            Ok(b) => write_json_str(out, &hex_of(&b)),
            Err(_) => out.push_str("null"),
        },
        other => write_json_str(out, &format!("{other:?}")),
    }
}

fn json_text(v: &Value) -> String {
    let mut s = String::new();
    json_into(&mut s, v);
    s
}

// ---------------------------------------------------------------------------
// Raw block scan (row count without decoding records)

fn read_long(r: &mut impl Read) -> Result<i64, ViewerError> {
    let mut acc: u64 = 0;
    for shift in (0..70).step_by(7) {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).map_err(map_io_err)?;
        acc |= u64::from(b[0] & 0x7F) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(((acc >> 1) as i64) ^ -((acc & 1) as i64));
        }
    }
    Err(ViewerError::Corrupt("avro varint is too long".to_string()))
}

fn skip_bytes(r: &mut BufReader<File>, n: u64) -> Result<(), ViewerError> {
    let n = i64::try_from(n).map_err(|_| ViewerError::Corrupt("avro length overflow".into()))?;
    r.seek_relative(n).map_err(map_io_err)
}

/// `total + count`, or `Corrupt` when block headers claim more records than a
/// 63-bit count can hold.
fn add_count(total: u64, count: u64) -> Result<u64, ViewerError> {
    total
        .checked_add(count)
        .filter(|t| *t <= i64::MAX as u64)
        .ok_or_else(|| ViewerError::Corrupt("avro block counts add up past 2^63".into()))
}

/// Sums record counts from block headers, seeking past each block's data.
fn scan_blocks(path: &Path) -> Result<u64, ViewerError> {
    let file = File::open(path).map_err(|e| ViewerError::Io(e.to_string()))?;
    let len = file
        .metadata()
        .map_err(|e| ViewerError::Io(e.to_string()))?
        .len();
    let mut r = BufReader::new(file);

    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).map_err(map_io_err)?;
    if &magic != b"Obj\x01" {
        return Err(ViewerError::Corrupt(
            "not an Avro container file (bad magic)".into(),
        ));
    }
    // Header metadata: a map of (string -> bytes), as counted blocks.
    loop {
        let mut count = read_long(&mut r)?;
        if count == 0 {
            break;
        }
        if count < 0 {
            count = -count;
            read_long(&mut r)?; // byte size of the block, not needed
        }
        for _ in 0..count {
            for _ in 0..2 {
                let n = read_long(&mut r)?;
                skip_bytes(
                    &mut r,
                    u64::try_from(n).map_err(|_| {
                        ViewerError::Corrupt("negative length in avro header".into())
                    })?,
                )?;
            }
        }
    }
    skip_bytes(&mut r, 16)?; // sync marker

    let mut total = 0u64;
    loop {
        if r.stream_position().map_err(map_io_err)? >= len {
            return Ok(total);
        }
        let count = read_long(&mut r)?;
        let size = read_long(&mut r)?;
        let (Ok(count), Ok(size)) = (u64::try_from(count), u64::try_from(size)) else {
            return Err(ViewerError::Corrupt(
                "negative block header in avro file".into(),
            ));
        };
        let end = r
            .stream_position()
            .map_err(map_io_err)?
            .saturating_add(size)
            .saturating_add(16);
        if end > len {
            return Err(ViewerError::Corrupt(
                "avro file is truncated inside a block".into(),
            ));
        }
        skip_bytes(&mut r, size + 16)?; // data and trailing sync marker
        total = add_count(total, count)?;
    }
}

// ---------------------------------------------------------------------------

impl AvroReader {
    /// Opens `path`, reads the schema and checks that the file has a record.
    pub fn open(path: &Path) -> Result<Self, ViewerError> {
        // First call wins and the setting is process-wide; the default of 32
        // levels rejects a linked list of ten nodes.
        apache_avro::util::max_decode_recursion_depth(AVRO_DECODE_DEPTH);
        let mut avro = Self::open_decoder(path)?;
        let writer = avro.writer_schema().clone();
        let mut names = HashMap::new();
        collect_names(&writer, &mut names);
        let root = Node::from_schema(
            &writer,
            &names,
            &mut HashSet::new(),
            &mut Expansion::default(),
        )?;

        // The first record decides emptiness; it is not consumed for good,
        // the decoder is reopened on the first read.
        match avro.next() {
            None => return Err(ViewerError::Empty),
            Some(Err(e)) => return Err(map_avro_err(e)),
            Some(Ok(_)) => {}
        }

        let schema = match &root {
            Node::Struct(fields) => Schema::new(
                fields
                    .iter()
                    .map(|(n, node)| Field::new(n, node.data_type(), node.nullable()))
                    .collect::<Vec<_>>(),
            ),
            other => Schema::new(vec![Field::new(
                "value",
                other.data_type(),
                other.nullable(),
            )]),
        };
        Ok(Self {
            path: path.to_path_buf(),
            node: root,
            schema: Arc::new(schema),
            total_rows: None,
            cursor: None,
        })
    }

    fn open_decoder(path: &Path) -> Result<AvroFile, ViewerError> {
        let file = File::open(path).map_err(|e| ViewerError::Io(e.to_string()))?;
        Reader::new(BufReader::new(file)).map_err(map_avro_err)
    }

    fn batch_of(&self, rows: &[Value]) -> Result<RecordBatch, ViewerError> {
        let columns: Vec<ArrayRef> = match &self.node {
            Node::Struct(fields) => {
                let mut cols = Vec::with_capacity(fields.len());
                for (idx, (_, node)) in fields.iter().enumerate() {
                    let col: Vec<&Value> = rows
                        .iter()
                        .map(|r| match r {
                            Value::Record(fs) => fs.get(idx).map_or(&NULL, |(_, v)| v),
                            _ => &NULL,
                        })
                        .collect();
                    cols.push(build(node, &col)?);
                }
                cols
            }
            node => vec![build(node, &rows.iter().collect::<Vec<_>>())?],
        };
        RecordBatch::try_new(Arc::clone(&self.schema), columns)
            .map_err(|e| ViewerError::Corrupt(e.to_string()))
    }
}

impl FormatReader for AvroReader {
    fn format_name(&self) -> &'static str {
        "avro"
    }

    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn row_count(&self) -> Option<u64> {
        self.total_rows
    }

    fn scan_row_count(&mut self) -> Result<Option<u64>, ViewerError> {
        if self.total_rows.is_none() {
            self.total_rows = Some(scan_blocks(&self.path)?);
        }
        Ok(self.total_rows)
    }

    fn read_range(
        &mut self,
        offset: u64,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<RecordBatch, ViewerError> {
        // A request cancelled before it starts is cancelled, even if it would match nothing.
        if cancel.load(Ordering::Relaxed) {
            return Err(ViewerError::Cancelled);
        }
        let empty = || RecordBatch::new_empty(Arc::clone(&self.schema));
        if limit == 0 || self.total_rows.is_some_and(|t| offset >= t) {
            return Ok(empty());
        }

        // Continue from the open decoder when the range is ahead of it,
        // otherwise start again from the first record.
        let (mut dec, mut pos) = match self.cursor.take() {
            Some((dec, pos)) if pos <= offset => (dec, pos),
            _ => (Self::open_decoder(&self.path)?, 0),
        };
        let mut rows: Vec<Value> = Vec::with_capacity(limit.min(4096));
        let mut exhausted = false;
        // Skip by decoding and discarding; check for cancel on every record.
        while pos < offset.saturating_add(limit as u64) {
            if cancel.load(Ordering::Relaxed) {
                // The decoder is dropped: its position is no longer trusted.
                return Err(ViewerError::Cancelled);
            }
            match dec.next() {
                None => {
                    exhausted = true;
                    break;
                }
                Some(Err(e)) => return Err(map_avro_err(e)),
                Some(Ok(v)) => {
                    if pos >= offset {
                        rows.push(v);
                    }
                    pos += 1;
                }
            }
        }
        if exhausted {
            self.total_rows.get_or_insert(pos);
        } else {
            self.cursor = Some((dec, pos));
        }
        if rows.is_empty() {
            return Ok(empty());
        }
        self.batch_of(&rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{Array, AsArray};
    use arrow::datatypes::{Float32Type, Float64Type};

    /// The decoder only yields values that match the schema, so these
    /// mismatches cannot come from a file; they pin the defensive errors.
    #[test]
    fn a_value_that_does_not_match_the_schema_is_corrupt() {
        let s = Value::String("x".into());
        let cases: Vec<(Node, Value)> = vec![
            (Node::Bool, Value::Int(1)),
            (Node::Int, s.clone()),
            (Node::Long, s.clone()),
            (Node::Float, s.clone()),
            (Node::Double, s.clone()),
            (Node::Str, Value::Int(1)),
            (Node::Bytes, Value::Int(1)),
            (Node::Date, s.clone()),
            (
                Node::Timestamp {
                    unit: TimeUnit::Millisecond,
                    utc: true,
                },
                s.clone(),
            ),
            (
                Node::Decimal {
                    precision: 5,
                    scale: 1,
                },
                Value::Int(1),
            ),
            (Node::Struct(vec![("a".into(), Node::Int)]), Value::Int(1)),
            (Node::List(Box::new(Node::Int)), Value::Int(1)),
            (Node::Map(Box::new(Node::Int)), Value::Int(1)),
        ];
        for (node, v) in cases {
            let r = build(&node, &[&v]);
            assert!(matches!(r, Err(ViewerError::Corrupt(_))), "{node:?} {v:?}");
        }
        // An Int that does not fit 32 bits is also a mismatch for an int column.
        assert!(i32_of(&Value::Long(i64::MAX)).is_err());
        // A decimal wider than 16 bytes cannot be an Arrow Decimal128.
        let wide = Value::Decimal(apache_avro::Decimal::new([1u8; 17]).unwrap());
        assert!(matches!(decimal_of(&wide), Err(ViewerError::Corrupt(_))));
    }

    #[test]
    fn int_values_widen_into_float_and_double_columns() {
        let vals = [
            Value::Int(3),
            Value::Long(4),
            Value::Float(0.5),
            Value::Null,
        ];
        let refs: Vec<&Value> = vals.iter().collect();
        let f = build(&Node::Float, &refs[..2]).unwrap();
        assert_eq!(
            f.as_primitive::<Float32Type>().values().to_vec(),
            vec![3.0, 4.0]
        );
        let d = build(&Node::Double, &refs).unwrap();
        let d = d.as_primitive::<Float64Type>();
        assert_eq!(d.value(0), 3.0);
        assert_eq!(d.value(1), 4.0);
        assert_eq!(d.value(2), 0.5);
        assert!(d.is_null(3));
    }

    #[test]
    fn json_text_covers_floats_and_decimals() {
        assert_eq!(json_text(&Value::Float(1.5)), "1.5");
        assert_eq!(json_text(&Value::Double(f64::INFINITY)), "\"inf\"");
        assert_eq!(json_text(&Value::Null), "null");
        let d = Value::Decimal(apache_avro::Decimal::new([0x0Au8]).unwrap());
        assert_eq!(json_text(&d), "\"0x0a\"");
    }

    #[test]
    fn block_counts_that_wrap_are_corrupt() {
        assert_eq!(add_count(2, 3).unwrap(), 5);
        assert!(add_count(i64::MAX as u64, 1).is_err());
        assert!(add_count(u64::MAX, 1).is_err());
    }

    fn zz(n: i64) -> Vec<u8> {
        let mut v = ((n << 1) ^ (n >> 63)) as u64;
        let mut out = Vec::new();
        loop {
            let b = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    /// A container with empty blocks that each claim `count` records.
    #[test]
    fn a_header_with_huge_block_counts_is_corrupt_not_wrapped() {
        let schema = br#""int""#;
        let sync = [9u8; 16];
        let mut f = b"Obj\x01".to_vec();
        f.extend(zz(1));
        f.extend(zz(11));
        f.extend(b"avro.schema");
        f.extend(zz(schema.len() as i64));
        f.extend(schema);
        f.extend(zz(0));
        f.extend(sync);
        for _ in 0..3 {
            f.extend(zz(i64::MAX)); // records in the block
            f.extend(zz(0)); // bytes of data
            f.extend(sync);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.avro");
        std::fs::write(&path, f).unwrap();
        assert!(matches!(scan_blocks(&path), Err(ViewerError::Corrupt(_))));
    }

    #[test]
    fn io_errors_map_to_typed_errors() {
        let eof = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        assert!(matches!(map_io_err(eof), ViewerError::Corrupt(_)));
        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(map_io_err(other), ViewerError::Io(_)));
    }
}
