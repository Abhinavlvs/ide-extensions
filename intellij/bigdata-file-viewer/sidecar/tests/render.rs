use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Int64Array,
    RecordBatch, StringArray, TimestampMicrosecondArray,
};
use arrow::datatypes::{DataType, Field, Schema, TimeUnit};
use bdfv_sidecar::render::{render_for_display, MAX_CELL_CHARS};

fn batch(cols: Vec<(&str, ArrayRef)>) -> RecordBatch {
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

fn text(b: &RecordBatch, col: usize) -> Vec<Option<String>> {
    let a = b
        .column(col)
        .as_any()
        .downcast_ref::<StringArray>()
        .expect("Utf8 column");
    (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                None
            } else {
                Some(a.value(i).to_string())
            }
        })
        .collect()
}

#[test]
fn render_keeps_primitive_columns_typed() {
    let b = batch(vec![
        ("i", Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef),
        ("b", Arc::new(BooleanArray::from(vec![true, false]))),
        ("s", Arc::new(StringArray::from(vec!["x", "y"]))),
    ]);
    let r = render_for_display(&b);
    assert_eq!(r.schema().field(0).data_type(), &DataType::Int64);
    assert_eq!(r.schema().field(1).data_type(), &DataType::Boolean);
    assert_eq!(r.schema().field(2).data_type(), &DataType::Utf8);
}

#[test]
fn render_decimal_date_timestamp_bytes() {
    let dec = Decimal128Array::from(vec![Some(1250), None, Some(-5)])
        .with_precision_and_scale(10, 2)
        .unwrap();
    let date = Date32Array::from(vec![19753, 0, 19723]);
    let ts =
        TimestampMicrosecondArray::from(vec![1_704_067_200_123_456_i64, 0, 951_782_400_000_000])
            .with_timezone("+00:00");
    let bin = BinaryArray::from_vec(vec![&[0xDE, 0xAD, 0xBE, 0xEF], &[], &[0x00, 0x0A]]);
    let r = render_for_display(&batch(vec![
        ("dec", Arc::new(dec) as ArrayRef),
        ("date", Arc::new(date)),
        ("ts", Arc::new(ts)),
        ("bin", Arc::new(bin)),
    ]));
    for c in 0..4 {
        assert_eq!(r.schema().field(c).data_type(), &DataType::Utf8);
    }
    assert_eq!(
        text(&r, 0),
        vec![Some("12.50".into()), None, Some("-0.05".into())]
    );
    assert_eq!(
        text(&r, 1),
        vec![
            Some("2024-01-31".into()),
            Some("1970-01-01".into()),
            Some("2024-01-01".into())
        ]
    );
    assert_eq!(
        text(&r, 2),
        vec![
            Some("2024-01-01T00:00:00.123456Z".into()),
            Some("1970-01-01T00:00:00Z".into()),
            Some("2000-02-29T00:00:00Z".into())
        ]
    );
    assert_eq!(
        text(&r, 3),
        vec![
            Some("0xdeadbeef".into()),
            Some("0x".into()),
            Some("0x000a".into())
        ]
    );
}

#[test]
fn render_timestamp_without_zone_is_still_iso() {
    let ts = TimestampMicrosecondArray::from(vec![1_704_067_200_000_000_i64]);
    assert_eq!(
        ts.data_type(),
        &DataType::Timestamp(TimeUnit::Microsecond, None)
    );
    let r = render_for_display(&batch(vec![("ts", Arc::new(ts) as ArrayRef)]));
    assert_eq!(text(&r, 0), vec![Some("2024-01-01T00:00:00".into())]);
}

#[test]
fn render_truncates_5mb_cell_to_10000_chars() {
    let big = "a".repeat(5 * 1024 * 1024);
    let multi = "é".repeat(20_000);
    let short = "short".to_string();
    let r = render_for_display(&batch(vec![(
        "s",
        Arc::new(StringArray::from(vec![
            Some(big),
            Some(multi),
            Some(short),
            None,
        ])) as ArrayRef,
    )]));
    let t = text(&r, 0);
    // 10_000 chars of content followed by the ellipsis: 10_001 chars in total.
    let c0 = t[0].as_ref().unwrap();
    assert_eq!(c0.chars().count(), MAX_CELL_CHARS + 1);
    assert!(c0.ends_with('…'));
    assert_eq!(c0.chars().filter(|&c| c == 'a').count(), MAX_CELL_CHARS);
    let c1 = t[1].as_ref().unwrap();
    assert_eq!(c1.chars().count(), MAX_CELL_CHARS + 1);
    assert!(c1.ends_with('…'));
    assert_eq!(t[2].as_deref(), Some("short"));
    assert_eq!(t[3], None);
}

#[test]
fn render_exactly_max_chars_is_not_truncated() {
    let s = "b".repeat(MAX_CELL_CHARS);
    let r = render_for_display(&batch(vec![(
        "s",
        Arc::new(StringArray::from(vec![s.clone()])) as ArrayRef,
    )]));
    assert_eq!(text(&r, 0), vec![Some(s)]);
}

fn ts_batch(tz: &str) -> RecordBatch {
    let ts = TimestampMicrosecondArray::from(vec![1_704_067_200_123_456_i64]).with_timezone(tz);
    batch(vec![("ts", Arc::new(ts) as ArrayRef)])
}

#[test]
fn render_timestamp_named_utc_zone() {
    let r = render_for_display(&ts_batch("UTC"));
    assert_eq!(
        text(&r, 0),
        vec![Some("2024-01-01T00:00:00.123456Z".into())]
    );
}

#[test]
fn render_timestamp_fixed_offset_zone() {
    let r = render_for_display(&ts_batch("+02:00"));
    assert_eq!(
        text(&r, 0),
        vec![Some("2024-01-01T02:00:00.123456+02:00".into())]
    );
}

#[test]
fn render_unparseable_zone_is_marked_not_placeholder() {
    let r = render_for_display(&ts_batch("Not/AZone"));
    let t = text(&r, 0)[0].clone().unwrap();
    assert_eq!(t, "<unrenderable Timestamp(µs, \"Not/AZone\")>");
}

#[test]
fn render_null_array_column_is_all_null() {
    let r = render_for_display(&batch(vec![(
        "n",
        Arc::new(arrow::array::NullArray::new(3)) as ArrayRef,
    )]));
    assert_eq!(text(&r, 0), vec![None, None, None]);
}

#[test]
fn half_float_is_widened_to_float32_with_nan_and_infinities() {
    use arrow::array::Float32Array;
    use arrow::compute::cast;
    let half = cast(
        &Float32Array::from(vec![
            Some(1.5),
            Some(f32::NAN),
            Some(f32::NEG_INFINITY),
            None,
        ]),
        &DataType::Float16,
    )
    .unwrap();
    let out = render_for_display(&batch(vec![("h", half)]));
    assert_eq!(out.column(0).data_type(), &DataType::Float32);
    let a = out
        .column(0)
        .as_any()
        .downcast_ref::<Float32Array>()
        .unwrap();
    assert_eq!(a.value(0), 1.5);
    assert!(a.value(1).is_nan());
    assert_eq!(a.value(2), f32::NEG_INFINITY);
    assert!(a.is_null(3));
}

#[test]
fn half_float_inside_a_list_renders_as_text() {
    use arrow::array::{Float32Array, ListArray};
    use arrow::buffer::OffsetBuffer;
    use arrow::compute::cast;
    let half = cast(
        &Float32Array::from(vec![0.25, f32::INFINITY]),
        &DataType::Float16,
    )
    .unwrap();
    let list = ListArray::new(
        Arc::new(Field::new("item", DataType::Float16, true)),
        OffsetBuffer::from_lengths([2]),
        half,
        None,
    );
    let out = render_for_display(&batch(vec![("l", Arc::new(list) as ArrayRef)]));
    assert_eq!(text(&out, 0), vec![Some(r#"[0.25,"inf"]"#.to_string())]);
}

#[test]
fn json_text_fields_are_embedded_not_quoted() {
    use arrow::array::StructArray;
    use arrow::datatypes::Fields;
    use bdfv_sidecar::render::JSON_TEXT_KEY;
    let raw = Field::new("u", DataType::Utf8, true).with_metadata(std::collections::HashMap::from(
        [(JSON_TEXT_KEY.to_string(), "true".to_string())],
    ));
    let plain = Field::new("s", DataType::Utf8, true);
    let st = StructArray::new(
        Fields::from(vec![raw, plain]),
        vec![
            Arc::new(StringArray::from(vec![r#""x""#])) as ArrayRef,
            Arc::new(StringArray::from(vec!["x"])) as ArrayRef,
        ],
        None,
    );
    let out = render_for_display(&batch(vec![("st", Arc::new(st) as ArrayRef)]));
    assert_eq!(
        text(&out, 0),
        vec![Some(r#"{"u":"x","s":"x"}"#.to_string())]
    );
}

#[test]
fn large_and_fixed_width_types_render_like_their_small_twins() {
    use arrow::array::{
        FixedSizeBinaryArray, Int32Array, LargeBinaryArray, LargeStringArray, TimestampSecondArray,
    };
    let b = batch(vec![
        (
            "ls",
            Arc::new(LargeStringArray::from(vec![Some("a"), None, Some("é")])) as ArrayRef,
        ),
        (
            "lb",
            Arc::new(LargeBinaryArray::from_opt_vec(vec![
                Some(&[1u8, 2][..]),
                None,
                Some(&[]),
            ])) as ArrayRef,
        ),
        (
            "fb",
            Arc::new(
                FixedSizeBinaryArray::try_from_iter([[0xABu8, 0xCD], [0, 1], [2, 3]].into_iter())
                    .unwrap(),
            ) as ArrayRef,
        ),
        (
            "ts",
            Arc::new(TimestampSecondArray::from(vec![0, 1, 2]).with_timezone("+00:00")) as ArrayRef,
        ),
        ("i", Arc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef),
    ]);
    let out = render_for_display(&b);
    assert_eq!(
        text(&out, 0),
        vec![Some("a".into()), None, Some("é".into())]
    );
    assert_eq!(
        text(&out, 1),
        vec![Some("0x0102".into()), None, Some("0x".into())]
    );
    assert_eq!(text(&out, 2)[0], Some("0xabcd".to_string()));
    assert_eq!(text(&out, 3)[1], Some("1970-01-01T00:00:01Z".to_string()));
}

#[test]
fn nested_values_are_escaped_and_typed_as_json() {
    use arrow::array::{
        Date32Array, FixedSizeListArray, Int32Array, Int32Builder, LargeBinaryArray,
        LargeListArray, LargeStringArray, ListArray, MapBuilder, StringBuilder,
    };
    use arrow::buffer::OffsetBuffer;

    // large list of large strings with characters JSON must escape
    let strs = LargeStringArray::from(vec![Some("q\"b\\n\n\r\t\u{1}"), None]);
    let ll = LargeListArray::new(
        Arc::new(Field::new("item", DataType::LargeUtf8, true)),
        OffsetBuffer::from_lengths([2]),
        Arc::new(strs),
        None,
    );
    // list of large binary and of dates (scalar fallback)
    let lb = ListArray::new(
        Arc::new(Field::new("item", DataType::LargeBinary, true)),
        OffsetBuffer::from_lengths([1]),
        Arc::new(LargeBinaryArray::from_opt_vec(vec![Some(&[0xFFu8][..])])),
        None,
    );
    let ld = ListArray::new(
        Arc::new(Field::new("item", DataType::Date32, true)),
        OffsetBuffer::from_lengths([1]),
        Arc::new(Date32Array::from(vec![0])),
        None,
    );
    let fsl = FixedSizeListArray::new(
        Arc::new(Field::new("item", DataType::Int32, true)),
        2,
        Arc::new(Int32Array::from(vec![1, 2])),
        None,
    );
    // map with a null-free int key and one with a string key
    let mut mb = MapBuilder::new(None, Int32Builder::new(), StringBuilder::new());
    mb.keys().append_value(7);
    mb.values().append_value("v");
    mb.append(true).unwrap();
    let int_keys = mb.finish();

    let out = render_for_display(&batch(vec![
        ("ll", Arc::new(ll) as ArrayRef),
        ("lb", Arc::new(lb) as ArrayRef),
        ("ld", Arc::new(ld) as ArrayRef),
        ("fsl", Arc::new(fsl) as ArrayRef),
        ("m", Arc::new(int_keys) as ArrayRef),
    ]));
    assert_eq!(
        text(&out, 0),
        vec![Some(r#"["q\"b\\n\n\r\t\u0001",null]"#.to_string())]
    );
    assert_eq!(text(&out, 1), vec![Some(r#"["0xff"]"#.to_string())]);
    assert_eq!(text(&out, 2), vec![Some(r#"["1970-01-01"]"#.to_string())]);
    assert_eq!(text(&out, 3), vec![Some("[1,2]".to_string())]);
    assert_eq!(text(&out, 4), vec![Some(r#"{"7":"v"}"#.to_string())]);
}
