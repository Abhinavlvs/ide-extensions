use std::process::Command;

#[test]
fn fixtures_have_expected_shape() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .arg(dir.path())
        .status()
        .expect("run gen_fixtures");
    assert!(status.success());

    let mut names: Vec<String> = ["flat", "nested", "nullable", "logical", "types"]
        .iter()
        .flat_map(|n| [format!("{n}.parquet"), format!("{n}.avro")])
        .collect();
    names.extend(
        [
            "corrupt.parquet",
            "empty.parquet",
            "empty.avro",
            "unsupported_codec.parquet",
            "zstd.parquet",
        ]
        .map(String::from),
    );
    for n in &names {
        assert!(dir.path().join(n).is_file(), "missing {n}");
    }
    let flat = std::fs::metadata(dir.path().join("flat.parquet"))
        .unwrap()
        .len();
    assert!(flat < 20 * 1024, "flat.parquet is {flat} bytes");
}

#[test]
fn fixtures_are_readable_or_fail_as_designed() {
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet::basic::Compression;
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use std::fs::File;

    let dir = tempfile::tempdir().unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_gen_fixtures"))
        .arg(dir.path())
        .status()
        .unwrap()
        .success());
    let p = |n: &str| dir.path().join(n);

    for (n, rows) in [("flat", 5), ("nested", 3), ("nullable", 4), ("logical", 3)] {
        let r = ParquetRecordBatchReaderBuilder::try_new(
            File::open(p(&format!("{n}.parquet"))).unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
        let total: usize = r.map(|b| b.unwrap().num_rows()).sum();
        assert_eq!(total, rows, "{n}.parquet");
        let avro = apache_avro::Reader::new(File::open(p(&format!("{n}.avro"))).unwrap()).unwrap();
        assert_eq!(
            avro.inspect(|v| assert!(v.is_ok())).count(),
            rows,
            "{n}.avro"
        );
    }

    // empty: schema but no rows
    let e = SerializedFileReader::new(File::open(p("empty.parquet")).unwrap()).unwrap();
    assert_eq!(e.metadata().file_metadata().num_rows(), 0);
    let e = apache_avro::Reader::new(File::open(p("empty.avro")).unwrap()).unwrap();
    assert_eq!(e.count(), 0);

    // corrupt: footer cannot be parsed
    assert!(SerializedFileReader::new(File::open(p("corrupt.parquet")).unwrap()).is_err());

    // zstd: a real ZSTD file that decodes
    let f = File::open(p("zstd.parquet")).unwrap();
    let meta = SerializedFileReader::new(f.try_clone().unwrap()).unwrap();
    assert!(matches!(
        meta.metadata().row_group(0).column(0).compression(),
        Compression::ZSTD(_)
    ));
    let rows: usize = ParquetRecordBatchReaderBuilder::try_new(f)
        .unwrap()
        .build()
        .unwrap()
        .map(|b| b.unwrap().num_rows())
        .sum();
    assert_eq!(rows, 6);

    // unsupported codec: footer says BROTLI, which this build does not include
    let f = File::open(p("unsupported_codec.parquet")).unwrap();
    let meta = SerializedFileReader::new(f).unwrap();
    for col in meta.metadata().row_group(0).columns() {
        assert!(matches!(col.compression(), Compression::BROTLI(_)));
    }
}
