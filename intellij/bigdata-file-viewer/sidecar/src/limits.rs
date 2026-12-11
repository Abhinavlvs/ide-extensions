//! Every resource limit of the sidecar in one place, so the numbers that
//! protect the process from hostile or merely huge files can be read, tested
//! and documented together (see `docs/testing.md`, "Limits").

/// Rows loaded on `open` unless `BDFV_CAP_ROWS` says otherwise.
pub const DEFAULT_CAP_ROWS: usize = 2_000_000;

/// Row budget for `load_all`.
pub const LOAD_ALL_BUDGET_ROWS: usize = 10_000_000;

/// Bytes of decoded Arrow data kept after `open` (512 MiB). Loading stops
/// once the rows read so far reach this size; the reply then has
/// `loaded < rows` and `capped = true`. The size is the Arrow memory of the
/// decoded rows, so a dictionary-encoded column counts its expanded form.
/// Peak memory while joining the chunks is about this plus the largest
/// column, so budget about twice this value of RSS.
pub const OPEN_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Bytes of decoded Arrow data held in total after `load_all` (1 GiB). Kept
/// below 2 GiB so no single Utf8 or Binary column can overflow its 32-bit
/// offsets when the chunks are joined.
pub const LOAD_ALL_BUDGET_BYTES: usize = 1024 * 1024 * 1024;

/// Bytes one chunk read aims for. The chunk row count adapts to the measured
/// bytes per row, so a file of 1 MiB cells is read a few rows at a time.
pub const CHUNK_TARGET_BYTES: usize = 16 * 1024 * 1024;

/// Rows of the first chunk when no bytes per row have been measured yet. One
/// row, because a single row can be tens of MiB.
pub const FIRST_CHUNK_ROWS: usize = 1;

/// Most rows one chunk read asks for.
pub const MAX_CHUNK_ROWS: usize = 8192;

/// Bytes a single `read_range` call may decode before it returns the rows it
/// has (64 MiB). The caller continues from where the rows end.
pub const READ_CALL_BYTES: usize = 64 * 1024 * 1024;

/// Payload bytes of one `page` frame the sidecar aims for (64 MiB). The
/// per-cell character cap is lowered for that page until the page fits.
pub const PAGE_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Largest frame the sidecar will write (240 MiB). The plugin buffers at most
/// 256 MiB per frame (and drains a larger page frame without buffering it,
/// failing only that request), so the sidecar answers with a typed error
/// instead of ever sending one.
pub const MAX_FRAME_BYTES: usize = 240 * 1024 * 1024;

/// Most uncompressed bytes one Parquet page may declare (256 MiB). The parquet
/// crate allocates a page's uncompressed size, as the page header claims it,
/// before decoding the page, so the headers are checked against this first.
/// Writers produce pages of about 1 MiB; a page over the cap is `Corrupt`.
pub const MAX_PARQUET_PAGE_BYTES: usize = 256 * 1024 * 1024;

/// Deepest nesting of struct, list and map types accepted in a schema.
pub const MAX_SCHEMA_DEPTH: usize = 64;

/// Deepest nesting of groups in a Parquet footer schema, root included. A
/// list takes two group levels in Parquet and one in Arrow, so this is
/// `2 * MAX_SCHEMA_DEPTH + 1`; the Arrow schema is checked against
/// `MAX_SCHEMA_DEPTH` after it is built.
pub const MAX_PARQUET_GROUP_DEPTH: usize = 2 * MAX_SCHEMA_DEPTH + 1;

/// Recursion limit for decoding one Avro value (the library default is 32).
/// A linked list takes about three levels per node, so this admits lists of
/// about 40 nodes. Value decoding and rendering use the stack, which the
/// worker thread gets 32 MiB of.
pub const AVRO_DECODE_DEPTH: usize = 128;

/// Stack of the worker thread (32 MiB of address space, committed on use).
pub const WORKER_STACK_BYTES: usize = 32 * 1024 * 1024;

/// Nodes an Avro schema may expand to once every reference to a named type is
/// written out (100,000). A schema of N records each naming the previous one
/// twice is 2^N nodes; the walk stops here instead of exhausting memory.
pub const MAX_SCHEMA_NODES: usize = 100_000;

/// Levels an Avro schema may nest while expanded, references included. Each
/// union, array, map and record counts one, so this is twice
/// `MAX_SCHEMA_DEPTH`.
pub const MAX_AVRO_SCHEMA_DEPTH: usize = 2 * MAX_SCHEMA_DEPTH;
