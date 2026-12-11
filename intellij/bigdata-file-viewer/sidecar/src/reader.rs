//! Format-independent reader trait and extension-based dispatch.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use arrow::array::RecordBatch;
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};

use crate::avro_reader::AvroReader;
use crate::error::ViewerError;
use crate::limits::MAX_SCHEMA_DEPTH;
use crate::parquet_reader::ParquetReader;

/// A file format the viewer can read. Readers are sequential-friendly: a range
/// at or after the previous one continues where it ended.
pub trait FormatReader: Send {
    /// Wire name of the format (`"parquet"`, `"avro"`).
    fn format_name(&self) -> &'static str;
    /// Arrow schema of the rows `read_range` returns.
    fn schema(&self) -> SchemaRef;
    /// Total rows if known without a scan.
    fn row_count(&self) -> Option<u64>;
    /// Computes the total row count when `row_count` is `None`, cheaply and
    /// without decoding rows, and caches it so `row_count` answers afterwards.
    /// Readers that know their count up front keep this default.
    fn scan_row_count(&mut self) -> Result<Option<u64>, ViewerError> {
        Ok(self.row_count())
    }
    /// Rows `[offset, offset + limit)` as one batch. Checks `cancel` between
    /// row groups/batches and returns `Cancelled` when set. A reader may
    /// return fewer rows than asked when they are very large (see
    /// `limits::READ_CALL_BYTES`); an empty batch means the file has no more
    /// rows in the range.
    fn read_range(
        &mut self,
        offset: u64,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<RecordBatch, ViewerError>;
}

/// Runs `f`, turning a panic inside a format library into `Corrupt`. The
/// libraries panic on some damaged files (for example a negative column
/// offset in a Parquet footer); to the user that is a corrupt file.
pub fn guard<T>(f: impl FnOnce() -> Result<T, ViewerError>) -> Result<T, ViewerError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| {
        let msg = panic_message(p.as_ref());
        // The default panic hook has already printed the location. Log the
        // outcome as well, so an unrelated bug that lands here is diagnosable
        // and not only visible as "the file is damaged". Stderr, never stdout.
        eprintln!("bdfv-sidecar: reader panicked, reporting corrupt: {msg}");
        Err(ViewerError::Corrupt(format!(
            "the file is damaged (decoder failed: {msg})"
        )))
    })
}

/// Text of a panic payload (`&str` or `String`; anything else is opaque).
/// The one implementation, shared by the readers and the protocol worker.
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unexpected failure".into())
}

/// Wraps a reader so a panic in its library surfaces as `Corrupt`.
struct Guarded(Box<dyn FormatReader>);

impl FormatReader for Guarded {
    fn format_name(&self) -> &'static str {
        self.0.format_name()
    }
    fn schema(&self) -> SchemaRef {
        self.0.schema()
    }
    fn row_count(&self) -> Option<u64> {
        self.0.row_count()
    }
    fn scan_row_count(&mut self) -> Result<Option<u64>, ViewerError> {
        guard(|| self.0.scan_row_count())
    }
    fn read_range(
        &mut self,
        offset: u64,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<RecordBatch, ViewerError> {
        guard(|| self.0.read_range(offset, limit, cancel))
    }
}

/// Fails with `Corrupt` when `schema` nests struct, list or map types deeper
/// than `limits::MAX_SCHEMA_DEPTH`. Rendering and sorting recurse over the
/// type, so the depth is bounded before any row is decoded.
pub fn check_schema_depth(schema: &Schema) -> Result<(), ViewerError> {
    fn too_deep(dt: &DataType, level: usize) -> bool {
        let child = |f: &Field| too_deep(f.data_type(), level + 1);
        // `level` counts the nesting types above `dt`, so a primitive leaf
        // under a full-depth struct chain is not itself a level.
        let nested = matches!(
            dt,
            DataType::Struct(_)
                | DataType::List(_)
                | DataType::LargeList(_)
                | DataType::FixedSizeList(..)
                | DataType::ListView(_)
                | DataType::LargeListView(_)
                | DataType::Map(..)
                | DataType::Union(..)
        );
        match dt {
            _ if nested && level > MAX_SCHEMA_DEPTH => true,
            DataType::Struct(fields) => fields.iter().any(|f| child(f)),
            DataType::List(f)
            | DataType::LargeList(f)
            | DataType::FixedSizeList(f, _)
            | DataType::ListView(f)
            | DataType::LargeListView(f)
            | DataType::Map(f, _) => child(f),
            DataType::Dictionary(_, v) => too_deep(v, level),
            DataType::Union(fields, _) => fields.iter().any(|(_, f)| child(f)),
            _ => false,
        }
    }
    if schema.fields().iter().any(|f| too_deep(f.data_type(), 1)) {
        return Err(depth_error());
    }
    Ok(())
}

/// The error for a schema nested deeper than the limit.
pub(crate) fn depth_error() -> ViewerError {
    ViewerError::Corrupt(format!(
        "nesting too deep: the schema nests structs, lists or maps more than {MAX_SCHEMA_DEPTH} levels deep (limit {MAX_SCHEMA_DEPTH})"
    ))
}

fn checked(r: Box<dyn FormatReader>) -> Result<Box<dyn FormatReader>, ViewerError> {
    check_schema_depth(&r.schema())?;
    Ok(r)
}

/// Opens a reader chosen by file extension (case-insensitive).
pub fn open_reader(path: &Path) -> Result<Box<dyn FormatReader>, ViewerError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("parquet") => checked(Box::new(Guarded(Box::new(guard(|| {
            ParquetReader::open(path)
        })?)))),
        Some("avro") => checked(Box::new(Guarded(Box::new(guard(|| {
            AvroReader::open(path)
        })?)))),
        Some(other) => Err(ViewerError::Io(format!(
            "unsupported file extension: .{other}"
        ))),
        None => Err(ViewerError::Io(
            "unsupported file: no extension".to_string(),
        )),
    }
}
