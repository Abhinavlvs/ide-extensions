//! Fixture generator for the bigdata-file-viewer sidecar.
//!
//! Usage:
//!   gen_fixtures <outdir>                       write the committed fixture set
//!   gen_fixtures --large <path> --rows N        write a large Parquet file (not committed)
//!   gen_fixtures --large-avro <path> --rows N   write a large Avro file, streamed (not committed)
//!
//! # unsupported_codec.parquet
//!
//! The sidecar builds `parquet` with the `snap`, `flate2` and `zstd` codec
//! features. LZ4, LZO and Brotli are OFF. This crate cannot write Brotli data
//! (enabling it for the generator would enable it for the reader too), so the
//! generator writes a small SNAPPY file and patches the column chunk codec in
//! the footer from SNAPPY (1) to BROTLI (4). The thrift compact encoding keeps
//! the footer the same length: the codec field is `0x15 <zigzag(codec)> 0x16`,
//! i.e. `15 02 16` becomes `15 08 16`. The reader checks the declared codecs
//! when it opens the file and maps BROTLI to `UnsupportedCodec`.
//!
//! # zstd.parquet
//!
//! A real ZSTD (default level) file with string, int, nullable, struct and
//! list columns.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use apache_avro::types::{Record, Value};
use apache_avro::{Codec as AvroCodec, Decimal as AvroDecimal, Schema as AvroSchema, Writer};
use arrow::array::*;
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Fields, Schema, TimeUnit};
use arrow::record_batch::RecordBatch;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--large") {
        let path = args.get(1).ok_or("--large needs a path")?;
        if args.get(2).map(String::as_str) != Some("--rows") {
            return Err("usage: gen_fixtures --large <path> --rows N".into());
        }
        let rows: u64 = args.get(3).ok_or("--rows needs N")?.parse()?;
        return write_large(Path::new(path), rows);
    }
    if args.first().map(String::as_str) == Some("--large-avro") {
        let path = args.get(1).ok_or("--large-avro needs a path")?;
        if args.get(2).map(String::as_str) != Some("--rows") {
            return Err("usage: gen_fixtures --large-avro <path> --rows N".into());
        }
        let rows: u64 = args.get(3).ok_or("--rows needs N")?.parse()?;
        return write_large_avro(Path::new(path), rows);
    }
    let out = args.first().ok_or("usage: gen_fixtures <outdir>")?;
    let out = Path::new(out);
    fs::create_dir_all(out)?;
    write_fixtures(out)
}

fn write_fixtures(out: &Path) -> Res<()> {
    write_parquet(
        &out.join("flat.parquet"),
        &[flat_batch()],
        Compression::UNCOMPRESSED,
    )?;
    write_parquet(
        &out.join("nested.parquet"),
        &[nested_batch()],
        Compression::UNCOMPRESSED,
    )?;
    write_parquet(
        &out.join("nullable.parquet"),
        &[nullable_batch()],
        Compression::UNCOMPRESSED,
    )?;
    write_parquet(
        &out.join("logical.parquet"),
        &[logical_batch()],
        Compression::UNCOMPRESSED,
    )?;

    write_parquet(
        &out.join("types.parquet"),
        &[types_batch()],
        Compression::UNCOMPRESSED,
    )?;

    let empty = RecordBatch::new_empty(flat_batch().schema());
    write_parquet_schema_only(&out.join("empty.parquet"), empty)?;

    // corrupt: valid file with the footer truncated (drops the trailing
    // footer length and magic, so the footer cannot be located).
    let flat = fs::read(out.join("flat.parquet"))?;
    fs::write(out.join("corrupt.parquet"), &flat[..flat.len() - 20])?;

    write_parquet(
        &out.join("zstd.parquet"),
        &[zstd_batch()],
        Compression::ZSTD(ZstdLevel::default()),
    )?;
    write_unsupported_codec(&out.join("unsupported_codec.parquet"))?;
    write_avro_fixtures(out)?;
    Ok(())
}

fn write_parquet(path: &Path, batches: &[RecordBatch], compression: Compression) -> Res<()> {
    let schema = batches.first().ok_or("no batches")?.schema();
    let props = WriterProperties::builder()
        .set_compression(compression)
        .build();
    let mut w = ArrowWriter::try_new(File::create(path)?, schema, Some(props))?;
    for b in batches {
        w.write(b)?;
    }
    w.close()?;
    Ok(())
}

/// A Parquet file with a schema and zero row groups.
fn write_parquet_schema_only(path: &Path, empty: RecordBatch) -> Res<()> {
    let w = ArrowWriter::try_new(File::create(path)?, empty.schema(), None)?;
    w.close()?;
    Ok(())
}

fn flat_batch() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int32, false),
        Field::new("big", DataType::Int64, false),
        Field::new("score", DataType::Float64, false),
        Field::new("active", DataType::Boolean, false),
        Field::new("name", DataType::Utf8, false),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(Int32Array::from(vec![1, 2, 3, 4, 5])),
            Arc::new(Int64Array::from(vec![10_000_000_000, 20, -30, 40, 50])),
            Arc::new(Float64Array::from(vec![1.5, -2.25, 0.0, 1e10, 7.125])),
            Arc::new(BooleanArray::from(vec![true, false, true, false, true])),
            Arc::new(StringArray::from(vec![
                "alpha", "beta", "gamma", "delta", "epsilon",
            ])),
        ],
    )
    .unwrap()
}

fn nested_batch() -> RecordBatch {
    // address: struct<city: utf8, zip: int32>
    let addr_fields = Fields::from(vec![
        Field::new("city", DataType::Utf8, false),
        Field::new("zip", DataType::Int32, false),
    ]);
    let address = StructArray::new(
        addr_fields.clone(),
        vec![
            Arc::new(StringArray::from(vec!["Paris", "Berlin", "Tokyo"])) as ArrayRef,
            Arc::new(Int32Array::from(vec![75001, 10115, 1000001])) as ArrayRef,
        ],
        None,
    );

    // orders: list<struct<sku: utf8, qty: int32>>; row lengths 2, 0, 1
    let item_fields = Fields::from(vec![
        Field::new("sku", DataType::Utf8, false),
        Field::new("qty", DataType::Int32, false),
    ]);
    let items = StructArray::new(
        item_fields.clone(),
        vec![
            Arc::new(StringArray::from(vec!["A-1", "B-2", "C-3"])) as ArrayRef,
            Arc::new(Int32Array::from(vec![1, 5, 2])) as ArrayRef,
        ],
        None,
    );
    let item_field = Arc::new(Field::new("item", DataType::Struct(item_fields), true));
    let orders = ListArray::new(
        item_field.clone(),
        OffsetBuffer::from_lengths([2, 0, 1]),
        Arc::new(items),
        None,
    );

    // tags: map<utf8, int32>; row lengths 2, 1, 0
    let mut mb = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    mb.keys().append_value("a");
    mb.values().append_value(1);
    mb.keys().append_value("b");
    mb.values().append_value(2);
    mb.append(true).unwrap();
    mb.keys().append_value("c");
    mb.values().append_value(3);
    mb.append(true).unwrap();
    mb.append(true).unwrap();
    let tags = mb.finish();

    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int32, false),
        Field::new("address", DataType::Struct(addr_fields), false),
        Field::new("orders", DataType::List(item_field), false),
        Field::new("tags", tags.data_type().clone(), false),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(Int32Array::from(vec![1, 2, 3])),
            Arc::new(address),
            Arc::new(orders),
            Arc::new(tags),
        ],
    )
    .unwrap()
}

fn nullable_batch() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int32, true),
        Field::new("big", DataType::Int64, true),
        Field::new("score", DataType::Float64, true),
        Field::new("active", DataType::Boolean, true),
        Field::new("name", DataType::Utf8, true),
        Field::new("all_null", DataType::Utf8, true),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(Int32Array::from(vec![Some(1), None, Some(3), None])),
            Arc::new(Int64Array::from(vec![None, Some(2), None, Some(4)])),
            Arc::new(Float64Array::from(vec![Some(1.5), None, None, Some(4.5)])),
            Arc::new(BooleanArray::from(vec![
                None,
                Some(true),
                Some(false),
                None,
            ])),
            Arc::new(StringArray::from(vec![Some("a"), None, Some("c"), None])),
            Arc::new(StringArray::from(vec![None::<&str>, None, None, None])),
        ],
    )
    .unwrap()
}

fn logical_batch() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("price", DataType::Decimal128(10, 2), false),
        Field::new("day", DataType::Date32, false),
        Field::new(
            "ts_ms",
            DataType::Timestamp(TimeUnit::Millisecond, None),
            false,
        ),
        Field::new(
            "ts_us",
            DataType::Timestamp(TimeUnit::Microsecond, None),
            false,
        ),
        Field::new("payload", DataType::Binary, false),
    ]));
    let price = Decimal128Array::from(vec![12345_i128, -250, 0])
        .with_precision_and_scale(10, 2)
        .unwrap();
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(price),
            // 2024-01-01, 1970-01-01, 2000-02-29
            Arc::new(Date32Array::from(vec![19723, 0, 11016])),
            Arc::new(TimestampMillisecondArray::from(vec![
                1_704_067_200_123,
                0,
                951_782_400_000,
            ])),
            Arc::new(TimestampMicrosecondArray::from(vec![
                1_704_067_200_123_456,
                0,
                951_782_400_000_001,
            ])),
            Arc::new(BinaryArray::from_vec(vec![
                &[0xDE, 0xAD, 0xBE, 0xEF],
                &[],
                &[0x00, 0x01],
            ])),
        ],
    )
    .unwrap()
}

/// One column of every type the viewer must show, 6 rows. Value patterns are
/// shared with `types.avro` where the format can express them: ties, nulls,
/// NaN and infinities, empty, multi-byte, emoji and very long strings.
fn types_batch() -> RecordBatch {
    let long: String = "0123456789abcdef".repeat(1000); // 16,000 chars
    let strs = StringArray::from(vec![
        Some(""),
        Some("plain"),
        Some("héllo wörld"),
        Some("日本語テキスト"),
        Some("emoji 😀🎉👨\u{200d}👩\u{200d}👧"),
        None,
    ]);
    let longs = StringArray::from(vec![
        Some("short"),
        None,
        Some(long.as_str()),
        Some(""),
        Some("short"),
        Some("tail"),
    ]);
    let f32s = Float32Array::from(vec![
        Some(1.5),
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        None,
        Some(1.5),
    ]);
    let f64s = Float64Array::from(vec![
        Some(1.5),
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
        None,
        Some(1.5),
    ]);
    let f16s = arrow::compute::cast(
        &Float32Array::from(vec![
            Some(1.5),
            Some(f32::NAN),
            Some(f32::INFINITY),
            Some(f32::NEG_INFINITY),
            None,
            Some(0.25),
        ]),
        &DataType::Float16,
    )
    .unwrap();
    let st_fields = Fields::from(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Utf8, true),
    ]);
    let st = StructArray::new(
        st_fields.clone(),
        vec![
            Arc::new(Int32Array::from(vec![
                Some(1),
                None,
                Some(3),
                Some(4),
                Some(5),
                Some(6),
            ])) as ArrayRef,
            Arc::new(StringArray::from(vec![
                Some("x"),
                Some("y"),
                None,
                Some("日本"),
                Some("😀"),
                Some("z"),
            ])) as ArrayRef,
        ],
        Some(vec![true, true, true, true, false, true].into()),
    );
    let mut lb = ListBuilder::new(Int32Builder::new());
    lb.values().append_value(1);
    lb.values().append_value(2);
    lb.append(true);
    lb.append(true); // empty list
    lb.values().append_null();
    lb.values().append_value(7);
    lb.append(true);
    lb.append(false); // null list
    lb.values().append_value(9);
    lb.append(true);
    lb.values().append_value(1);
    lb.values().append_value(2);
    lb.append(true);
    let li = lb.finish();
    let mut mb = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    for row in 0..6 {
        match row {
            0 => {
                mb.keys().append_value("a");
                mb.values().append_value(1);
                mb.append(true).unwrap();
            }
            1 => mb.append(true).unwrap(),
            2 => {
                mb.keys().append_value("k");
                mb.values().append_null();
                mb.keys().append_value("z");
                mb.values().append_value(2);
                mb.append(true).unwrap();
            }
            3 => mb.append(false).unwrap(),
            _ => {
                mb.keys().append_value("a");
                mb.values().append_value(1);
                mb.append(true).unwrap();
            }
        }
    }
    let mp = mb.finish();
    let price = Decimal128Array::from(vec![
        Some(12345_i128),
        Some(-250),
        None,
        Some(12345),
        Some(0),
        Some(99_999_999),
    ])
    .with_precision_and_scale(10, 2)
    .unwrap();
    let ts_ms = vec![
        Some(1_704_067_200_123_i64),
        Some(0),
        None,
        Some(-1_000),
        Some(1_704_067_200_123),
        Some(951_782_400_000),
    ];
    let ts_us: Vec<Option<i64>> = ts_ms.iter().map(|v| v.map(|m| m * 1000 + 7)).collect();
    let fields = vec![
        Field::new("s", DataType::Utf8, true),
        Field::new("long_s", DataType::Utf8, true),
        Field::new("i32", DataType::Int32, true),
        Field::new("i64", DataType::Int64, true),
        Field::new("u64", DataType::UInt64, true),
        Field::new("f32", DataType::Float32, true),
        Field::new("f64", DataType::Float64, true),
        Field::new("f16", DataType::Float16, true),
        Field::new("flag", DataType::Boolean, true),
        Field::new(
            "ts_ms_utc",
            DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())),
            true,
        ),
        Field::new(
            "ts_ms_local",
            DataType::Timestamp(TimeUnit::Millisecond, None),
            true,
        ),
        Field::new(
            "ts_us_utc",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            true,
        ),
        Field::new(
            "ts_us_local",
            DataType::Timestamp(TimeUnit::Microsecond, None),
            true,
        ),
        Field::new("day", DataType::Date32, true),
        Field::new("price", DataType::Decimal128(10, 2), true),
        Field::new("payload", DataType::Binary, true),
        Field::new("st", DataType::Struct(st_fields), true),
        Field::new("li", li.data_type().clone(), true),
        Field::new("mp", mp.data_type().clone(), true),
        Field::new("all_null", DataType::Int32, true),
    ];
    RecordBatch::try_new(
        Arc::new(Schema::new(fields)),
        vec![
            Arc::new(strs),
            Arc::new(longs),
            Arc::new(Int32Array::from(vec![
                Some(3),
                Some(-1),
                None,
                Some(3),
                Some(i32::MAX),
                Some(i32::MIN),
            ])),
            Arc::new(Int64Array::from(vec![
                Some(10_000_000_000),
                None,
                Some(-5),
                Some(10_000_000_000),
                Some(0),
                Some(7),
            ])),
            Arc::new(UInt64Array::from(vec![
                Some(1),
                Some(u64::from(u32::MAX)),
                None,
                Some(1),
                Some(0),
                Some(9),
            ])),
            Arc::new(f32s),
            Arc::new(f64s),
            f16s,
            Arc::new(BooleanArray::from(vec![
                Some(true),
                Some(false),
                None,
                Some(true),
                Some(false),
                Some(true),
            ])),
            Arc::new(TimestampMillisecondArray::from(ts_ms.clone()).with_timezone("UTC")),
            Arc::new(TimestampMillisecondArray::from(ts_ms)),
            Arc::new(TimestampMicrosecondArray::from(ts_us.clone()).with_timezone("UTC")),
            Arc::new(TimestampMicrosecondArray::from(ts_us)),
            Arc::new(Date32Array::from(vec![
                Some(19723),
                Some(0),
                None,
                Some(-1),
                Some(19723),
                Some(11016),
            ])),
            Arc::new(price),
            Arc::new(BinaryArray::from_opt_vec(vec![
                Some(&[0xDE, 0xAD][..]),
                Some(&[]),
                None,
                Some(&[0x00]),
                Some(&[0xDE, 0xAD]),
                Some(&[0xFF, 0xFF, 0xFF]),
            ])),
            Arc::new(st),
            Arc::new(li),
            Arc::new(mp),
            Arc::new(Int32Array::from(vec![None::<i32>; 6])),
        ],
    )
    .unwrap()
}

/// Six rows: string, int, nullable string and double, a struct and a list.
fn zstd_batch() -> RecordBatch {
    let city_fields = Fields::from(vec![
        Field::new("city", DataType::Utf8, false),
        Field::new("zip", DataType::Int32, false),
    ]);
    let address = StructArray::new(
        city_fields.clone(),
        vec![
            Arc::new(StringArray::from(vec![
                "Paris", "Berlin", "Tokyo", "Lima", "Oslo", "Rome",
            ])) as ArrayRef,
            Arc::new(Int32Array::from(vec![
                75001, 10115, 1000001, 15001, 150, 100,
            ])) as ArrayRef,
        ],
        None,
    );
    let mut tags = ListBuilder::new(StringBuilder::new());
    for row in [&["a", "b"][..], &[], &["c"], &["d", "e", "f"], &[], &["g"]] {
        for t in row {
            tags.values().append_value(t);
        }
        tags.append(true);
    }
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int32, false),
        Field::new("name", DataType::Utf8, false),
        Field::new("note", DataType::Utf8, true),
        Field::new("score", DataType::Float64, true),
        Field::new("address", DataType::Struct(city_fields), false),
        Field::new(
            "tags",
            DataType::List(Arc::new(Field::new("item", DataType::Utf8, true))),
            true,
        ),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(Int32Array::from(vec![3, 1, 6, 2, 5, 4])),
            Arc::new(StringArray::from(vec![
                "gamma", "alpha", "zeta", "beta", "epsilon", "delta",
            ])),
            Arc::new(StringArray::from(vec![
                Some("first"),
                None,
                Some("third"),
                None,
                None,
                Some("sixth"),
            ])),
            Arc::new(Float64Array::from(vec![
                Some(2.5),
                None,
                Some(-1.0),
                Some(9.75),
                None,
                Some(0.0),
            ])),
            Arc::new(address),
            Arc::new(tags.finish()),
        ],
    )
    .unwrap()
}

fn write_unsupported_codec(path: &Path) -> Res<()> {
    write_parquet(path, &[flat_batch()], Compression::SNAPPY)?;
    let mut bytes = fs::read(path)?;
    // Patch only inside the footer. Footer length is the LE u32 before the
    // trailing "PAR1".
    let n = bytes.len();
    let flen = u32::from_le_bytes(bytes[n - 8..n - 4].try_into()?) as usize;
    let footer_start = n - 8 - flen;
    let mut patched = 0;
    for i in footer_start..n - 8 - 2 {
        if bytes[i..i + 3] == [0x15, 0x02, 0x16] {
            bytes[i + 1] = 0x08; // zigzag(4) = BROTLI
            patched += 1;
        }
    }
    if patched != 5 {
        return Err(format!("expected to patch 5 column chunks, patched {patched}").into());
    }
    File::create(path)?.write_all(&bytes)?;
    Ok(())
}

fn write_avro_fixtures(out: &Path) -> Res<()> {
    // flat
    let flat = AvroSchema::parse_str(
        r#"{"type":"record","name":"Flat","fields":[
        {"name":"id","type":"int"},{"name":"big","type":"long"},
        {"name":"score","type":"double"},{"name":"active","type":"boolean"},
        {"name":"name","type":"string"}]}"#,
    )?;
    let mut w = Writer::with_codec(&flat, File::create(out.join("flat.avro"))?, AvroCodec::Null)?;
    for (i, name) in ["alpha", "beta", "gamma", "delta", "epsilon"]
        .iter()
        .enumerate()
    {
        let mut r = Record::new(&flat).unwrap();
        r.put("id", i as i32 + 1);
        r.put("big", [10_000_000_000_i64, 20, -30, 40, 50][i]);
        r.put("score", [1.5, -2.25, 0.0, 1e10, 7.125][i]);
        r.put("active", i % 2 == 0);
        r.put("name", *name);
        w.append_value(r)?;
    }
    w.flush()?;

    // nested: struct, list of struct, map, union, enum
    let nested = AvroSchema::parse_str(
        r#"{"type":"record","name":"Nested","fields":[
        {"name":"id","type":"int"},
        {"name":"address","type":{"type":"record","name":"Address","fields":[
            {"name":"city","type":"string"},{"name":"zip","type":"int"}]}},
        {"name":"orders","type":{"type":"array","items":{"type":"record","name":"Item","fields":[
            {"name":"sku","type":"string"},{"name":"qty","type":"int"}]}}},
        {"name":"tags","type":{"type":"map","values":"int"}},
        {"name":"choice","type":["null","string","int"]},
        {"name":"color","type":{"type":"enum","name":"Color","symbols":["RED","GREEN","BLUE"]}}]}"#,
    )?;
    let mut w = Writer::with_codec(
        &nested,
        File::create(out.join("nested.avro"))?,
        AvroCodec::Null,
    )?;
    let cities = [("Paris", 75001), ("Berlin", 10115), ("Tokyo", 1000001)];
    let order_rows: [Vec<(&str, i32)>; 3] =
        [vec![("A-1", 1), ("B-2", 5)], vec![], vec![("C-3", 2)]];
    let colors = ["RED", "GREEN", "BLUE"];
    for i in 0..3 {
        let mut r = Record::new(&nested).unwrap();
        r.put("id", i as i32 + 1);
        r.put(
            "address",
            Value::Record(vec![
                ("city".into(), Value::String(cities[i].0.into())),
                ("zip".into(), Value::Int(cities[i].1)),
            ]),
        );
        r.put(
            "orders",
            Value::Array(
                order_rows[i]
                    .iter()
                    .map(|(s, q)| {
                        Value::Record(vec![
                            ("sku".into(), Value::String((*s).into())),
                            ("qty".into(), Value::Int(*q)),
                        ])
                    })
                    .collect(),
            ),
        );
        let tags: std::collections::HashMap<String, Value> = match i {
            0 => [
                ("a".to_string(), Value::Int(1)),
                ("b".to_string(), Value::Int(2)),
            ]
            .into(),
            1 => [("c".to_string(), Value::Int(3))].into(),
            _ => Default::default(),
        };
        r.put("tags", Value::Map(tags));
        r.put(
            "choice",
            match i {
                0 => Value::Union(0, Box::new(Value::Null)),
                1 => Value::Union(1, Box::new(Value::String("text".into()))),
                _ => Value::Union(2, Box::new(Value::Int(42))),
            },
        );
        r.put("color", Value::Enum(i as u32, colors[i].into()));
        w.append_value(r)?;
    }
    w.flush()?;

    // nullable: every column nullable, nulls in each, plus an all-null column
    let nullable = AvroSchema::parse_str(
        r#"{"type":"record","name":"Nullable","fields":[
        {"name":"id","type":["null","int"]},{"name":"big","type":["null","long"]},
        {"name":"score","type":["null","double"]},{"name":"active","type":["null","boolean"]},
        {"name":"name","type":["null","string"]},{"name":"all_null","type":["null","string"]}]}"#,
    )?;
    let mut w = Writer::with_codec(
        &nullable,
        File::create(out.join("nullable.avro"))?,
        AvroCodec::Null,
    )?;
    let u = |idx: u32, v: Value| Value::Union(idx, Box::new(v));
    let null = || Value::Union(0, Box::new(Value::Null));
    for i in 0..4 {
        let mut r = Record::new(&nullable).unwrap();
        let odd = i % 2 == 1;
        r.put("id", if odd { null() } else { u(1, Value::Int(i + 1)) });
        r.put(
            "big",
            if odd {
                u(1, Value::Long(i as i64 + 1))
            } else {
                null()
            },
        );
        r.put(
            "score",
            if i == 0 || i == 3 {
                u(1, Value::Double(i as f64 + 1.5))
            } else {
                null()
            },
        );
        r.put(
            "active",
            if i == 1 || i == 2 {
                u(1, Value::Boolean(i == 1))
            } else {
                null()
            },
        );
        r.put(
            "name",
            if odd {
                null()
            } else {
                u(1, Value::String(if i == 0 { "a" } else { "c" }.into()))
            },
        );
        r.put("all_null", null());
        w.append_value(r)?;
    }
    w.flush()?;

    // logical: decimal, date, timestamp-millis, timestamp-micros, bytes
    let logical = AvroSchema::parse_str(
        r#"{"type":"record","name":"Logical","fields":[
        {"name":"price","type":{"type":"bytes","logicalType":"decimal","precision":10,"scale":2}},
        {"name":"day","type":{"type":"int","logicalType":"date"}},
        {"name":"ts_ms","type":{"type":"long","logicalType":"timestamp-millis"}},
        {"name":"ts_us","type":{"type":"long","logicalType":"timestamp-micros"}},
        {"name":"payload","type":"bytes"}]}"#,
    )?;
    let mut w = Writer::with_codec(
        &logical,
        File::create(out.join("logical.avro"))?,
        AvroCodec::Null,
    )?;
    let prices: [i64; 3] = [12345, -250, 0];
    let days = [19723, 0, 11016];
    let ms = [1_704_067_200_123_i64, 0, 951_782_400_000];
    let us = [1_704_067_200_123_456_i64, 0, 951_782_400_000_001];
    let payloads: [&[u8]; 3] = [&[0xDE, 0xAD, 0xBE, 0xEF], &[], &[0x00, 0x01]];
    for i in 0..3 {
        let mut r = Record::new(&logical).unwrap();
        r.put(
            "price",
            Value::Decimal(AvroDecimal::new((prices[i] as i32).to_be_bytes())?),
        );
        r.put("day", Value::Date(days[i]));
        r.put("ts_ms", Value::TimestampMillis(ms[i]));
        r.put("ts_us", Value::TimestampMicros(us[i]));
        r.put("payload", Value::Bytes(payloads[i].to_vec()));
        w.append_value(r)?;
    }
    w.flush()?;

    write_avro_types(&out.join("types.avro"))?;

    // empty: schema, no records
    let mut w = Writer::with_codec(
        &flat,
        File::create(out.join("empty.avro"))?,
        AvroCodec::Null,
    )?;
    w.flush()?;
    Ok(())
}

/// Avro twin of `types_batch`: every type Avro can express, 6 rows, with the
/// same value patterns (ties, nulls, NaN/inf, empty, multi-byte, emoji, long).
fn write_avro_types(path: &Path) -> Res<()> {
    let schema = AvroSchema::parse_str(
        r#"{"type":"record","name":"Types","fields":[
        {"name":"s","type":["null","string"]},
        {"name":"long_s","type":["null","string"]},
        {"name":"i32","type":["null","int"]},
        {"name":"i64","type":["null","long"]},
        {"name":"f32","type":["null","float"]},
        {"name":"f64","type":["null","double"]},
        {"name":"flag","type":["null","boolean"]},
        {"name":"ts_ms_utc","type":["null",{"type":"long","logicalType":"timestamp-millis"}]},
        {"name":"ts_ms_local","type":["null",{"type":"long","logicalType":"local-timestamp-millis"}]},
        {"name":"ts_us_utc","type":["null",{"type":"long","logicalType":"timestamp-micros"}]},
        {"name":"ts_us_local","type":["null",{"type":"long","logicalType":"local-timestamp-micros"}]},
        {"name":"day","type":["null",{"type":"int","logicalType":"date"}]},
        {"name":"time_ms","type":{"type":"int","logicalType":"time-millis"}},
        {"name":"time_us","type":{"type":"long","logicalType":"time-micros"}},
        {"name":"price","type":["null",{"type":"bytes","logicalType":"decimal","precision":10,"scale":2}]},
        {"name":"payload","type":["null","bytes"]},
        {"name":"fx","type":{"type":"fixed","name":"Fx","size":2}},
        {"name":"uid","type":{"type":"string","logicalType":"uuid"}},
        {"name":"color","type":{"type":"enum","name":"Color","symbols":["RED","GREEN","BLUE"]}},
        {"name":"choice","type":["null","string","int"]},
        {"name":"st","type":["null",{"type":"record","name":"St","fields":[
            {"name":"a","type":["null","int"]},{"name":"b","type":["null","string"]}]}]},
        {"name":"li","type":["null",{"type":"array","items":["null","int"]}]},
        {"name":"mp","type":["null",{"type":"map","values":["null","int"]}]},
        {"name":"tree","type":{"type":"record","name":"Tree","fields":[
            {"name":"v","type":"int"},{"name":"next","type":["null","Tree"]}]}},
        {"name":"all_null","type":["null","string"]},
        {"name":"only_null","type":"null"}]}"#,
    )?;
    let mut w = Writer::with_codec(&schema, File::create(path)?, AvroCodec::Null)?;
    let long = "0123456789abcdef".repeat(1000);
    let u = |idx: u32, v: Value| Value::Union(idx, Box::new(v));
    let null = || Value::Union(0, Box::new(Value::Null));
    let opt = |present: bool, v: Value| if present { u(1, v) } else { null() };
    let strs: [Option<&str>; 6] = [
        Some(""),
        Some("plain"),
        Some("héllo wörld"),
        Some("日本語テキスト"),
        Some("emoji 😀🎉👨\u{200d}👩\u{200d}👧"),
        None,
    ];
    let longs: [Option<&str>; 6] = [
        Some("short"),
        None,
        Some(long.as_str()),
        Some(""),
        Some("short"),
        Some("tail"),
    ];
    let i32s = [
        Some(3),
        Some(-1),
        None,
        Some(3),
        Some(i32::MAX),
        Some(i32::MIN),
    ];
    let i64s = [
        Some(10_000_000_000_i64),
        None,
        Some(-5),
        Some(10_000_000_000),
        Some(0),
        Some(7),
    ];
    let f32s = [
        Some(1.5_f32),
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        None,
        Some(1.5),
    ];
    let f64s = [
        Some(1.5_f64),
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
        None,
        Some(1.5),
    ];
    let flags = [
        Some(true),
        Some(false),
        None,
        Some(true),
        Some(false),
        Some(true),
    ];
    let ms = [
        Some(1_704_067_200_123_i64),
        Some(0),
        None,
        Some(-1_000),
        Some(1_704_067_200_123),
        Some(951_782_400_000),
    ];
    let days = [
        Some(19723),
        Some(0),
        None,
        Some(-1),
        Some(19723),
        Some(11016),
    ];
    let prices = [
        Some(12345_i32),
        Some(-250),
        None,
        Some(12345),
        Some(0),
        Some(99_999_999),
    ];
    let payloads: [Option<&[u8]>; 6] = [
        Some(&[0xDE, 0xAD]),
        Some(&[]),
        None,
        Some(&[0x00]),
        Some(&[0xDE, 0xAD]),
        Some(&[0xFF, 0xFF, 0xFF]),
    ];
    let colors = ["RED", "GREEN", "BLUE", "RED", "GREEN", "BLUE"];
    for i in 0..6 {
        let mut r = Record::new(&schema).unwrap();
        r.put(
            "s",
            opt(
                strs[i].is_some(),
                Value::String(strs[i].unwrap_or("").into()),
            ),
        );
        r.put(
            "long_s",
            opt(
                longs[i].is_some(),
                Value::String(longs[i].unwrap_or("").into()),
            ),
        );
        r.put(
            "i32",
            opt(i32s[i].is_some(), Value::Int(i32s[i].unwrap_or(0))),
        );
        r.put(
            "i64",
            opt(i64s[i].is_some(), Value::Long(i64s[i].unwrap_or(0))),
        );
        r.put(
            "f32",
            opt(f32s[i].is_some(), Value::Float(f32s[i].unwrap_or(0.0))),
        );
        r.put(
            "f64",
            opt(f64s[i].is_some(), Value::Double(f64s[i].unwrap_or(0.0))),
        );
        r.put(
            "flag",
            opt(
                flags[i].is_some(),
                Value::Boolean(flags[i].unwrap_or(false)),
            ),
        );
        let m = ms[i].unwrap_or(0);
        r.put("ts_ms_utc", opt(ms[i].is_some(), Value::TimestampMillis(m)));
        r.put(
            "ts_ms_local",
            opt(ms[i].is_some(), Value::LocalTimestampMillis(m)),
        );
        r.put(
            "ts_us_utc",
            opt(ms[i].is_some(), Value::TimestampMicros(m * 1000 + 7)),
        );
        r.put(
            "ts_us_local",
            opt(ms[i].is_some(), Value::LocalTimestampMicros(m * 1000 + 7)),
        );
        r.put(
            "day",
            opt(days[i].is_some(), Value::Date(days[i].unwrap_or(0))),
        );
        r.put("time_ms", Value::TimeMillis(3_723_004 * (i as i32 % 3)));
        r.put("time_us", Value::TimeMicros(3_723_004_005 * (i as i64 % 3)));
        r.put(
            "price",
            opt(
                prices[i].is_some(),
                Value::Decimal(AvroDecimal::new(prices[i].unwrap_or(0).to_be_bytes())?),
            ),
        );
        r.put(
            "payload",
            opt(
                payloads[i].is_some(),
                Value::Bytes(payloads[i].unwrap_or(&[]).to_vec()),
            ),
        );
        r.put("fx", Value::Fixed(2, vec![i as u8, 0xAB]));
        r.put(
            "uid",
            Value::String(format!("12345678-9abc-def0-1234-56789abcdef{}", i % 2)),
        );
        r.put(
            "color",
            Value::Enum([0, 1, 2, 0, 1, 2][i], colors[i].into()),
        );
        r.put(
            "choice",
            match i % 3 {
                0 => null(),
                1 => u(1, Value::String("text".into())),
                _ => u(2, Value::Int(42)),
            },
        );
        r.put(
            "st",
            if i == 4 {
                null()
            } else {
                u(
                    1,
                    Value::Record(vec![
                        ("a".into(), opt(i != 1, Value::Int(i as i32 + 1))),
                        (
                            "b".into(),
                            opt(
                                i != 2,
                                Value::String(["x", "y", "z", "日本", "😀", "z"][i].into()),
                            ),
                        ),
                    ]),
                )
            },
        );
        r.put(
            "li",
            match i {
                0 | 5 => u(
                    1,
                    Value::Array(vec![u(1, Value::Int(1)), u(1, Value::Int(2))]),
                ),
                1 => u(1, Value::Array(vec![])),
                2 => u(1, Value::Array(vec![null(), u(1, Value::Int(7))])),
                3 => null(),
                _ => u(1, Value::Array(vec![u(1, Value::Int(9))])),
            },
        );
        r.put(
            "mp",
            match i {
                1 => u(1, Value::Map(Default::default())),
                2 => u(
                    1,
                    Value::Map(
                        [
                            ("k".to_string(), null()),
                            ("z".to_string(), u(1, Value::Int(2))),
                        ]
                        .into(),
                    ),
                ),
                3 => null(),
                _ => u(
                    1,
                    Value::Map([("a".to_string(), u(1, Value::Int(1)))].into()),
                ),
            },
        );
        r.put(
            "tree",
            Value::Record(vec![
                ("v".into(), Value::Int(i as i32)),
                (
                    "next".into(),
                    if i % 2 == 0 {
                        null()
                    } else {
                        u(
                            1,
                            Value::Record(vec![
                                ("v".into(), Value::Int(100 + i as i32)),
                                ("next".into(), null()),
                            ]),
                        )
                    },
                ),
            ]),
        );
        r.put("all_null", null());
        r.put("only_null", Value::Null);
        w.append_value(r)?;
    }
    w.flush()?;
    Ok(())
}

/// Deterministic scrambled value of `i` (splitmix64), so sorts on `rnd` and
/// `tag` see unordered input rather than the already-sorted `id` order.
fn scramble(i: u64) -> u64 {
    let mut z = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn write_large(path: &Path, rows: u64) -> Res<()> {
    const ROW_GROUP: u64 = 100_000;
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("name", DataType::Utf8, false),
        Field::new("score", DataType::Float64, false),
        Field::new(
            "ts",
            DataType::Timestamp(TimeUnit::Microsecond, None),
            false,
        ),
        Field::new("maybe", DataType::Int32, true),
        Field::new("rnd", DataType::Int64, false),
        Field::new("tag", DataType::Utf8, false),
    ]));
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut w = ArrowWriter::try_new(File::create(path)?, schema.clone(), Some(props))?;
    let mut start = 0u64;
    while start < rows {
        let n = ROW_GROUP.min(rows - start);
        let ids: Vec<i64> = (start..start + n).map(|i| i as i64).collect();
        let names: Vec<String> = (start..start + n).map(|i| format!("row-{i}")).collect();
        let scores: Vec<f64> = (start..start + n)
            .map(|i| (i % 1000) as f64 / 7.0)
            .collect();
        let ts: Vec<i64> = (start..start + n)
            .map(|i| 1_700_000_000_000_000 + i as i64 * 1_000)
            .collect();
        let maybe: Vec<Option<i32>> = (start..start + n)
            .map(|i| {
                if i % 5 == 0 {
                    None
                } else {
                    Some((i % 977) as i32)
                }
            })
            .collect();
        let rnd: Vec<i64> = (start..start + n)
            .map(|i| (scramble(i) >> 1) as i64)
            .collect();
        let tag: Vec<String> = (start..start + n)
            .map(|i| format!("{:016x}", scramble(i ^ 0x5555)))
            .collect();
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(ids)),
                Arc::new(StringArray::from(names)),
                Arc::new(Float64Array::from(scores)),
                Arc::new(TimestampMicrosecondArray::from(ts)),
                Arc::new(Int32Array::from(maybe)),
                Arc::new(Int64Array::from(rnd)),
                Arc::new(StringArray::from(tag)),
            ],
        )?;
        w.write(&batch)?;
        w.flush()?; // end the row group so memory stays bounded
        start += n;
    }
    w.close()?;
    Ok(())
}

/// Same columns as `write_large`, appended record by record so memory stays
/// bounded (the writer flushes a block whenever its buffer fills).
fn write_large_avro(path: &Path, rows: u64) -> Res<()> {
    let schema = AvroSchema::parse_str(
        r#"{"type":"record","name":"Large","fields":[
            {"name":"id","type":"long"},
            {"name":"name","type":"string"},
            {"name":"score","type":"double"},
            {"name":"ts","type":{"type":"long","logicalType":"timestamp-micros"}},
            {"name":"maybe","type":["null","int"]},
            {"name":"rnd","type":"long"},
            {"name":"tag","type":"string"}
        ]}"#,
    )?;
    let file = std::io::BufWriter::new(File::create(path)?);
    let mut w = Writer::with_codec(&schema, file, AvroCodec::Snappy)?;
    for i in 0..rows {
        let mut r = Record::new(&schema).ok_or("not a record schema")?;
        r.put("id", i as i64);
        r.put("name", format!("row-{i}"));
        r.put("score", (i % 1000) as f64 / 7.0);
        r.put(
            "ts",
            Value::TimestampMicros(1_700_000_000_000_000 + i as i64 * 1_000),
        );
        r.put(
            "maybe",
            if i % 5 == 0 {
                Value::Union(0, Box::new(Value::Null))
            } else {
                Value::Union(1, Box::new(Value::Int((i % 977) as i32)))
            },
        );
        r.put("rnd", (scramble(i) >> 1) as i64);
        r.put("tag", format!("{:016x}", scramble(i ^ 0x5555)));
        w.append_value(r)?;
    }
    w.flush()?;
    Ok(())
}
