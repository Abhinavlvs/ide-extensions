//! Helpers shared by the integration tests (matrix, mutation, stress, ...).
//! Public and hidden so every test binary can use them without dead-code noise.

use std::path::{Path, PathBuf};

use arrow::array::{Array, RecordBatch};
use arrow::util::display::{ArrayFormatter, FormatOptions};

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(name)
}

/// Fixtures that open successfully.
pub const READABLE: &[&str] = &[
    "flat.parquet",
    "flat.avro",
    "nested.parquet",
    "nested.avro",
    "nullable.parquet",
    "nullable.avro",
    "logical.parquet",
    "logical.avro",
    "types.parquet",
    "types.avro",
];

/// Every committed fixture, readable or not.
pub const ALL: &[&str] = &[
    "flat.parquet",
    "flat.avro",
    "nested.parquet",
    "nested.avro",
    "nullable.parquet",
    "nullable.avro",
    "logical.parquet",
    "logical.avro",
    "types.parquet",
    "types.avro",
    "empty.parquet",
    "empty.avro",
    "corrupt.parquet",
    "unsupported_codec.parquet",
    "zstd.parquet",
];

/// Rows of `b` as display text; `None` is a null cell.
pub fn cells(b: &RecordBatch) -> Vec<Vec<Option<String>>> {
    let opts = FormatOptions::default();
    let fmts: Vec<ArrayFormatter> = b
        .columns()
        .iter()
        .map(|c| ArrayFormatter::try_new(c.as_ref(), &opts).unwrap())
        .collect();
    (0..b.num_rows())
        .map(|r| {
            b.columns()
                .iter()
                .zip(&fmts)
                .map(|(c, f)| (!c.is_null(r)).then(|| f.value(r).to_string()))
                .collect()
        })
        .collect()
}

/// xorshift64: deterministic, no dependency.
pub struct Rng(pub u64);
impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
}

impl Rng {
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}
