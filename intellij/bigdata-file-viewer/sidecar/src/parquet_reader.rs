//! Parquet reader over `parquet::arrow`, decoding only the row groups a range needs.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::compute::concat_batches;
use arrow::datatypes::SchemaRef;
use arrow::error::ArrowError;
use parquet::arrow::arrow_reader::{
    ArrowReaderMetadata, ParquetRecordBatchReaderBuilder, RowSelection, RowSelector,
};
use parquet::basic::Compression;
use parquet::errors::ParquetError;

use crate::error::ViewerError;
use crate::limits::{
    CHUNK_TARGET_BYTES, MAX_PARQUET_GROUP_DEPTH, MAX_PARQUET_PAGE_BYTES, READ_CALL_BYTES,
};
use crate::reader::{depth_error, FormatReader};

/// Most rows the Parquet decoder produces per batch.
const MAX_BATCH_ROWS: usize = 1024;

/// Parquet reader: decodes only the row groups, and within them only the rows,
/// a range needs.
pub struct ParquetReader {
    path: PathBuf,
    meta: ArrowReaderMetadata,
    schema: SchemaRef,
    total_rows: u64,
    /// (first row index, row count) per row group.
    groups: Vec<(u64, u64)>,
    /// Largest bytes per row seen so far, in decoded Arrow form. It starts at
    /// the footer's uncompressed size per row and only grows, and it sizes the
    /// decoder batch so a batch of large rows stays near `CHUNK_TARGET_BYTES`.
    row_bytes: usize,
    /// Row groups whose page headers have been checked against the page cap.
    pages_checked: Vec<bool>,
}

/// Parquet's message for a codec compiled out of this build.
const DISABLED_FEATURE: &str = "Disabled feature at compile time";

fn map_err(e: ParquetError) -> ViewerError {
    let text = e.to_string();
    match e {
        ParquetError::External(src) if src.downcast_ref::<std::io::Error>().is_some() => {
            ViewerError::Io(text)
        }
        _ if text.contains(DISABLED_FEATURE) => ViewerError::UnsupportedCodec(text),
        _ => ViewerError::Corrupt(text),
    }
}

fn map_arrow_err(e: ArrowError) -> ViewerError {
    match e {
        ArrowError::IoError(m, _) => ViewerError::Io(m),
        other => {
            let text = other.to_string();
            if text.contains(DISABLED_FEATURE) {
                ViewerError::UnsupportedCodec(text)
            } else {
                ViewerError::Corrupt(text)
            }
        }
    }
}

fn is_supported(c: Compression) -> bool {
    matches!(
        c,
        Compression::UNCOMPRESSED
            | Compression::SNAPPY
            | Compression::GZIP(_)
            | Compression::ZSTD(_)
    )
}

impl ParquetReader {
    /// Opens `path` and reads its footer. Fails with `Corrupt` when the schema
    /// nests deeper than `MAX_PARQUET_GROUP_DEPTH`, before the library builds the
    /// (recursive) schema tree.
    pub fn open(path: &Path) -> Result<Self, ViewerError> {
        let file = File::open(path).map_err(|e| ViewerError::Io(e.to_string()))?;
        check_footer_depth(&file)?;
        let meta = ArrowReaderMetadata::load(&file, Default::default()).map_err(map_err)?;
        let pq = meta.metadata();

        // Check the declared codecs up front: this is sturdier than matching
        // error text from the decoder, and fails before any data is read.
        for rg in pq.row_groups() {
            for col in rg.columns() {
                if !is_supported(col.compression()) {
                    return Err(ViewerError::UnsupportedCodec(format!(
                        "column '{}' uses {:?}; only UNCOMPRESSED, SNAPPY, GZIP and ZSTD are supported",
                        col.column_path(),
                        col.compression()
                    )));
                }
            }
        }

        let counts: Vec<i64> = pq.row_groups().iter().map(|rg| rg.num_rows()).collect();
        let (groups, start) = group_ranges(&counts)?;
        if start == 0 {
            return Err(ViewerError::Empty);
        }
        let row_bytes = pq
            .row_groups()
            .iter()
            .map(|rg| (rg.total_byte_size().max(0) / rg.num_rows().max(1)) as usize)
            .max()
            .unwrap_or(0);
        Ok(Self {
            row_bytes,
            pages_checked: vec![false; groups.len()],
            path: path.to_path_buf(),
            schema: meta.schema().clone(),
            meta,
            total_rows: start,
            groups,
        })
    }
}

/// `(first row, row count)` per row group and the total, from the row counts a
/// footer declares. A negative count is taken as empty; a total that does not
/// fit in 63 bits is `Corrupt`, never a wrapped number.
fn group_ranges(counts: &[i64]) -> Result<(Vec<(u64, u64)>, u64), ViewerError> {
    let mut groups = Vec::with_capacity(counts.len());
    let mut start = 0u64;
    for &c in counts {
        let n = c.max(0) as u64;
        groups.push((start, n));
        start = start
            .checked_add(n)
            .filter(|t| *t <= i64::MAX as u64)
            .ok_or_else(|| ViewerError::Corrupt("parquet row counts add up past 2^63".into()))?;
    }
    Ok((groups, start))
}

// ---------------------------------------------------------------------------
// Schema depth, checked on the raw footer.
//
// The parquet crate turns the flat schema list of the footer into a tree, and
// then into an Arrow schema, by recursion. A schema nested a few hundred
// levels deep overflows the stack, and a stack overflow aborts the process.
// So the nesting is measured here first, iteratively, on the Thrift compact
// encoding of `FileMetaData.schema`, which the library itself reads flat.

/// Largest footer scanned (the library has its own limits beyond this).
const MAX_FOOTER_SCAN: u64 = 256 * 1024 * 1024;

/// Nesting the scan accepts while skipping a field it does not read.
const SKIP_DEPTH: u32 = 32;

struct Compact<R: Read> {
    r: R,
}

impl<R: Read> Compact<R> {
    fn byte(&mut self) -> Option<u8> {
        let mut b = [0u8; 1];
        self.r.read_exact(&mut b).ok()?;
        Some(b[0])
    }

    fn varint(&mut self) -> Option<u64> {
        let mut acc = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.byte()?;
            acc |= u64::from(b & 0x7F).checked_shl(shift).unwrap_or(0);
            if b & 0x80 == 0 {
                return Some(acc);
            }
        }
        None
    }

    fn zigzag(&mut self) -> Option<i64> {
        let v = self.varint()?;
        Some(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    /// Field header: `(id, type)`, or `None` at the end of the struct.
    fn field(&mut self, last_id: i16) -> Option<Option<(i16, u8)>> {
        let b = self.byte()?;
        if b == 0 {
            return Some(None);
        }
        let ty = b & 0x0F;
        let delta = (b >> 4) as i16;
        let id = if delta == 0 {
            self.zigzag()? as i16
        } else {
            last_id.checked_add(delta)?
        };
        Some(Some((id, ty)))
    }

    fn skip_n(&mut self, n: u64) -> Option<()> {
        let copied = std::io::copy(&mut (&mut self.r).take(n), &mut std::io::sink()).ok()?;
        (copied == n).then_some(())
    }

    /// Skips one value of compact type `ty`, at most `depth` levels deep.
    fn skip(&mut self, ty: u8, depth: u32) -> Option<()> {
        if depth == 0 {
            return None;
        }
        match ty {
            1 | 2 => Some(()),
            3 => self.skip_n(1),
            4..=6 => self.varint().map(|_| ()),
            7 => self.skip_n(8),
            8 => {
                let n = self.varint()?;
                self.skip_n(n)
            }
            9 | 10 => {
                let head = self.byte()?;
                let n = match head >> 4 {
                    15 => self.varint()?,
                    n => u64::from(n),
                };
                for _ in 0..n {
                    self.skip_elem(head & 0x0F, depth - 1)?;
                }
                Some(())
            }
            11 => {
                let n = self.varint()?;
                if n > 0 {
                    let kv = self.byte()?;
                    for _ in 0..n {
                        self.skip_elem(kv >> 4, depth - 1)?;
                        self.skip_elem(kv & 0x0F, depth - 1)?;
                    }
                }
                Some(())
            }
            12 => self.skip_struct(depth - 1),
            _ => None,
        }
    }

    /// Like `skip`, for a list or map element: a bool takes one byte there.
    fn skip_elem(&mut self, ty: u8, depth: u32) -> Option<()> {
        if ty == 1 || ty == 2 {
            self.skip_n(1)
        } else {
            self.skip(ty, depth)
        }
    }

    fn skip_struct(&mut self, depth: u32) -> Option<()> {
        let mut last = 0;
        while let Some((id, ty)) = self.field(last)? {
            self.skip(ty, depth)?;
            last = id;
        }
        Some(())
    }

    /// Reads one `PageHeader` and returns `(uncompressed, compressed)` page
    /// sizes (fields 2 and 3). The library does not check the compact type of
    /// those fields either, so any integer type is accepted, and a repeated
    /// field counts as its largest value. `None` when a size is missing.
    fn page_header(&mut self) -> Option<(i64, i64)> {
        let (mut unc, mut comp) = (None::<i64>, None::<i64>);
        let mut last = 0;
        while let Some((id, ty)) = self.field(last)? {
            match (id, ty) {
                (2 | 3, 3..=6) => {
                    let v = if ty == 3 {
                        i64::from(self.byte()? as i8)
                    } else {
                        self.zigzag()?
                    };
                    let slot = if id == 2 { &mut unc } else { &mut comp };
                    *slot = Some(slot.map_or(v, |o| o.max(v)));
                }
                _ => self.skip(ty, SKIP_DEPTH)?,
            }
            last = id;
        }
        Some((unc?, comp?))
    }

    /// Reads one `SchemaElement` and returns its `num_children` (field 5).
    /// The library does not check the compact type of that field, so any
    /// integer type is accepted here, and a repeated field counts as its
    /// largest value. Everything else is skipped by its declared type.
    fn schema_element(&mut self) -> Option<i64> {
        let mut children = 0i64;
        let mut last = 0;
        while let Some((id, ty)) = self.field(last)? {
            match (id, ty) {
                (5, 3) => children = children.max(i64::from(self.byte()? as i8)),
                (5, 4..=6) => children = children.max(self.zigzag()?),
                _ => self.skip(ty, SKIP_DEPTH)?,
            }
            last = id;
        }
        Some(children)
    }

    /// Group nesting of one `FileMetaData.schema` list whose header byte has
    /// been read. Elements are read as structs whatever the header says,
    /// which is what the library does.
    fn schema_list_depth(&mut self, head: u8, limit: usize) -> Option<usize> {
        let n = match head >> 4 {
            15 => self.varint()?,
            n => u64::from(n),
        };
        // Children still to come, per open group.
        let mut open: Vec<i64> = Vec::new();
        let mut deepest = 0;
        for _ in 0..n {
            let children = self.schema_element()?;
            if let Some(top) = open.last_mut() {
                *top -= 1;
            }
            if children > 0 {
                open.push(children);
                deepest = deepest.max(open.len());
                if deepest > limit {
                    return Some(deepest);
                }
            }
            while open.last() == Some(&0) {
                open.pop();
            }
        }
        Some(deepest)
    }

    /// Deepest group nesting of any schema list in `FileMetaData`, stopping
    /// as soon as it passes `limit`. Fails closed: field 2 is taken as the
    /// schema whatever its compact type (a list or a set is read, any other
    /// type is refused), it may appear more than once, and the whole struct is
    /// scanned. `None` means the footer has a shape this scan does not
    /// understand, and the caller refuses the file.
    fn schema_depth(&mut self, limit: usize) -> Option<usize> {
        let mut last = 0;
        let mut deepest = 0;
        while let Some((id, ty)) = self.field(last)? {
            if id == 2 {
                if ty != 9 && ty != 10 {
                    return None;
                }
                let head = self.byte()?;
                deepest = deepest.max(self.schema_list_depth(head, limit)?);
                if deepest > limit {
                    return Some(deepest);
                }
            } else {
                self.skip(ty, SKIP_DEPTH)?;
            }
            last = id;
        }
        Some(deepest)
    }
}

/// Rejects a file whose footer schema nests deeper than `MAX_PARQUET_GROUP_DEPTH`.
fn check_footer_depth(mut file: &File) -> Result<(), ViewerError> {
    let io = |e: std::io::Error| ViewerError::Io(e.to_string());
    let len = file.metadata().map_err(io)?.len();
    if len < 12 {
        return Ok(()); // too short to scan; the library reports it
    }
    let mut tail = [0u8; 8];
    file.seek(SeekFrom::Start(len - 8)).map_err(io)?;
    file.read_exact(&mut tail).map_err(io)?;
    let footer = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    if &tail[4..] != b"PAR1" || footer > len - 8 {
        return Ok(()); // not a footer the library will accept either
    }
    if footer > MAX_FOOTER_SCAN {
        return Err(ViewerError::Corrupt(format!(
            "parquet footer is {footer} bytes, over the {MAX_FOOTER_SCAN} byte limit"
        )));
    }
    file.seek(SeekFrom::Start(len - 8 - footer)).map_err(io)?;
    let mut scan = Compact {
        r: std::io::BufReader::new(file.take(footer)),
    };
    match scan.schema_depth(MAX_PARQUET_GROUP_DEPTH) {
        Some(d) if d > MAX_PARQUET_GROUP_DEPTH => Err(depth_error()),
        Some(_) => Ok(()),
        None => Err(ViewerError::Corrupt(
            "parquet footer has a shape the viewer cannot check".into(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Page sizes, checked on the raw page headers.
//
// The parquet crate sizes the buffer it decompresses a page into from the
// page header's `uncompressed_page_size` (up to 2 GiB) before it looks at the
// data. So the sizes are read here first, from the headers only, and a page
// that claims more than `MAX_PARQUET_PAGE_BYTES` is refused as corrupt.

/// Bytes of a page header read first; a larger header is read again with
/// `MAX_PAGE_HEADER` bytes.
const PAGE_HEADER_PEEK: u64 = 8 * 1024;
const MAX_PAGE_HEADER: u64 = 1024 * 1024;

fn parse_page_header(buf: &[u8]) -> Option<(usize, i64, i64)> {
    let mut c = Compact {
        r: std::io::Cursor::new(buf),
    };
    let (unc, comp) = c.page_header()?;
    Some((c.r.position() as usize, unc, comp))
}

/// Checks the declared size of every page of one column chunk.
fn check_chunk_pages(file: &File, name: &str, start: u64, len: u64) -> Result<(), ViewerError> {
    let io = |e: std::io::Error| ViewerError::Io(e.to_string());
    let bad = |m: String| ViewerError::Corrupt(format!("column '{name}': {m}"));
    let mut offset = start;
    let end = start.saturating_add(len);
    let mut index = 0usize;
    let mut f = file;
    while offset < end {
        let mut header = None;
        for peek in [PAGE_HEADER_PEEK, MAX_PAGE_HEADER] {
            let mut buf = Vec::new();
            f.seek(SeekFrom::Start(offset)).map_err(io)?;
            f.take(peek.min(end - offset))
                .read_to_end(&mut buf)
                .map_err(io)?;
            header = parse_page_header(&buf);
            if header.is_some() || (buf.len() as u64) < peek {
                break;
            }
        }
        let (hlen, unc, comp) =
            header.ok_or_else(|| bad(format!("page {index} has an unreadable header")))?;
        if unc < 0 || comp < 0 {
            return Err(bad(format!("page {index} declares a negative size")));
        }
        if unc as u64 > MAX_PARQUET_PAGE_BYTES as u64 {
            return Err(bad(format!(
                "page {index} declares {unc} uncompressed bytes, over the {MAX_PARQUET_PAGE_BYTES} byte limit"
            )));
        }
        offset = offset
            .saturating_add(hlen as u64)
            .saturating_add(comp as u64);
        if offset > end {
            return Err(bad(format!("page {index} runs past the end of the column")));
        }
        index += 1;
    }
    Ok(())
}

impl FormatReader for ParquetReader {
    fn format_name(&self) -> &'static str {
        "parquet"
    }

    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn row_count(&self) -> Option<u64> {
        Some(self.total_rows)
    }

    fn read_range(
        &mut self,
        offset: u64,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<RecordBatch, ViewerError> {
        self.read_range_observed(offset, limit, cancel, &mut |_| {})
    }
}

impl ParquetReader {
    /// Like `read_range`, calling `after_group(index)` once each row group has
    /// been decoded. Exists so tests can cancel deterministically mid-read.
    #[doc(hidden)]
    pub fn read_range_observed(
        &mut self,
        offset: u64,
        limit: usize,
        cancel: &AtomicBool,
        after_group: &mut dyn FnMut(usize),
    ) -> Result<RecordBatch, ViewerError> {
        // A request cancelled before it starts is cancelled, even if it would match nothing.
        if cancel.load(Ordering::Relaxed) {
            return Err(ViewerError::Cancelled);
        }
        if limit == 0 || offset >= self.total_rows {
            return Ok(RecordBatch::new_empty(Arc::clone(&self.schema)));
        }
        let end = offset.saturating_add(limit as u64).min(self.total_rows);
        let mut out: Vec<RecordBatch> = Vec::new();
        let mut bytes = 0usize;

        'groups: for idx in 0..self.groups.len() {
            let (gstart, grows) = self.groups[idx];
            let gend = gstart + grows;
            if gend <= offset || gstart >= end {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(ViewerError::Cancelled);
            }
            // Rows of this group the range wants, relative to its start.
            let from = (offset.max(gstart) - gstart) as usize;
            let to = (end.min(gend) - gstart) as usize;
            let mut selectors = Vec::with_capacity(2);
            if from > 0 {
                selectors.push(RowSelector::skip(from));
            }
            selectors.push(RowSelector::select(to - from));
            let file = File::open(&self.path).map_err(|e| ViewerError::Io(e.to_string()))?;
            if !self.pages_checked[idx] {
                for col in self.meta.metadata().row_group(idx).columns() {
                    // `byte_range()` panics on a negative footer value; the
                    // reader's panic guard reports that as `Corrupt`.
                    let (start, len) = col.byte_range();
                    let name = col.column_path().to_string();
                    check_chunk_pages(&file, &name, start, len)?;
                }
                self.pages_checked[idx] = true;
            }
            let reader =
                ParquetRecordBatchReaderBuilder::new_with_metadata(file, self.meta.clone())
                    .with_row_groups(vec![idx])
                    .with_row_selection(RowSelection::from(selectors))
                    .with_batch_size(
                        (CHUNK_TARGET_BYTES / self.row_bytes.max(1))
                            .clamp(1, MAX_BATCH_ROWS)
                            .min(to - from),
                    )
                    .build()
                    .map_err(map_err)?;
            for batch in reader {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ViewerError::Cancelled);
                }
                let batch = batch.map_err(map_arrow_err)?;
                let size = batch.get_array_memory_size();
                self.row_bytes = self.row_bytes.max(size / batch.num_rows().max(1));
                bytes = bytes.saturating_add(size);
                out.push(batch);
                // Very large rows: hand back what is decoded; the caller
                // asks again from where these rows end.
                if bytes >= READ_CALL_BYTES {
                    break 'groups;
                }
            }
            after_group(idx);
        }

        if out.is_empty() {
            return Ok(RecordBatch::new_empty(Arc::clone(&self.schema)));
        }
        concat_batches(&self.schema, &out).map_err(|e| ViewerError::Corrupt(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How a hostile footer spells its schema. The parquet crate reads
    /// `FileMetaData` field 2 and `SchemaElement` field 5 without checking
    /// their compact types, so each of these still gets a deep tree built.
    #[derive(Clone, Copy)]
    enum Shape {
        Plain,
        /// Field 2 declared as a set.
        Set,
        /// `num_children` declared as i8, i16 or i64.
        ChildrenI8,
        ChildrenI16,
        ChildrenI64,
        /// A shallow schema first, then the deep one as a second field 2.
        Duplicate,
    }

    fn list_head(v: &mut Vec<u8>, count: usize) {
        v.push(0xF0 | 12); // more than 14 elements, of structs
        let mut len = count as u64;
        while len >= 0x80 {
            v.push((len as u8 & 0x7F) | 0x80);
            len >>= 7;
        }
        v.push(len as u8);
    }

    /// Thrift compact bytes of a `FileMetaData` whose schema is a chain of
    /// `n` groups, each with one child, ending in one leaf.
    fn chain_footer_as(n: usize, shape: Shape) -> Vec<u8> {
        let mut v = vec![0x15, 0x02]; // field 1 (version) = 1
        if matches!(shape, Shape::Duplicate) {
            // field 2: a valid two-element schema, as a 15-element-or-less list
            v.extend([0x19, 0x2C, 0x55, 0x02, 0x00, 0x00]);
            v.extend([0x09, 0x04]); // field 2 again, explicit id
        } else if matches!(shape, Shape::Set) {
            v.push(0x1A);
        } else {
            v.push(0x19);
        }
        list_head(&mut v, n + 1);
        let element: &[u8] = match shape {
            Shape::ChildrenI8 => &[0x53, 0x01, 0x00],
            Shape::ChildrenI16 => &[0x54, 0x02, 0x00],
            Shape::ChildrenI64 => &[0x56, 0x02, 0x00],
            _ => &[0x55, 0x02, 0x00],
        };
        for _ in 0..n {
            v.extend(element); // SchemaElement { num_children: 1 }
        }
        v.push(0x00); // the leaf: an empty element
        v.push(0x00); // end of FileMetaData
        v
    }

    fn chain_footer(n: usize) -> Vec<u8> {
        chain_footer_as(n, Shape::Plain)
    }

    fn depth_of(footer: &[u8], limit: usize) -> Option<usize> {
        Compact { r: footer }.schema_depth(limit)
    }

    #[test]
    fn the_footer_scan_measures_group_nesting_iteratively() {
        assert_eq!(depth_of(&chain_footer(5), 1000), Some(5));
        assert_eq!(depth_of(&chain_footer(1000), 2000), Some(1000));
        // Past the limit it stops early with a depth above it.
        assert!(depth_of(&chain_footer(100_000), 129).unwrap() > 129);
        // A truncated footer is not scannable; the library reports it.
        let cut = chain_footer(50);
        assert_eq!(depth_of(&cut[..cut.len() - 10], 129), None);
    }

    fn file_with_footer(footer: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let mut f = b"PAR1".to_vec();
        f.extend(footer);
        f.extend((footer.len() as u32).to_le_bytes());
        f.extend(b"PAR1");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hostile.parquet");
        std::fs::write(&path, f).unwrap();
        (dir, path)
    }

    #[test]
    fn a_file_with_a_hostile_footer_is_refused_before_the_library_sees_it() {
        let shapes = [
            Shape::Plain,
            Shape::Set,
            Shape::ChildrenI8,
            Shape::ChildrenI16,
            Shape::ChildrenI64,
            Shape::Duplicate,
        ];
        for shape in shapes {
            for n in [200, 100_000, 1_000_000] {
                let (_dir, path) = file_with_footer(&chain_footer_as(n, shape));
                match ParquetReader::open(&path) {
                    Err(ViewerError::Corrupt(m)) => {
                        assert!(m.contains("nesting too deep"), "{m}")
                    }
                    other => panic!("depth {n}: {:?}", other.err()),
                }
            }
        }
    }

    #[test]
    fn a_footer_the_scan_cannot_read_is_refused_not_skipped() {
        // Field 2 declared as a struct, then as a binary: no list to measure.
        for bad in [vec![0x2C, 0x00, 0x00], vec![0x28, 0x01, b'x', 0x00]] {
            let (_dir, path) = file_with_footer(&bad);
            assert!(matches!(
                ParquetReader::open(&path),
                Err(ViewerError::Corrupt(m)) if m.contains("cannot check")
            ));
        }
    }

    #[test]
    fn row_counts_that_wrap_are_corrupt() {
        assert_eq!(
            group_ranges(&[3, 4]).unwrap(),
            (vec![(0, 3), (3, 4)], 7),
            "ordinary counts are laid out in order"
        );
        assert_eq!(group_ranges(&[-5, 2]).unwrap().1, 2, "negative is empty");
        // Three groups of i64::MAX rows would wrap a u64 sum in a release build.
        let wrap = [i64::MAX, i64::MAX, i64::MAX];
        assert!(matches!(group_ranges(&wrap), Err(ViewerError::Corrupt(_))));
        // Two of them fit in a u64 but not in 63 bits.
        assert!(group_ranges(&[i64::MAX, 1]).is_err());
    }
}
