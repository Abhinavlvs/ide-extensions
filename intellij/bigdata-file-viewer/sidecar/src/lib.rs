//! Sidecar library: Avro and Parquet readers for the bigdata-file-viewer plugin.

#![warn(missing_docs)]

pub mod avro_reader;
pub mod error;
pub mod export;
pub mod filter;
pub mod limits;
pub mod parquet_reader;
pub mod protocol;
pub mod reader;
pub mod render;
pub mod session;
pub mod sort;
#[doc(hidden)]
pub mod testsupport;
