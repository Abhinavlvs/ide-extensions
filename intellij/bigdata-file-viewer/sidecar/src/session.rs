//! An open file: reader, the capped in-memory rows, and the current filter
//! and sort.
//!
//! Rows are held typed. A sort keeps only a permutation, and `page` takes
//! the requested window and renders it, so no second full copy is made. A
//! filter keeps only a match mask. The view (what paging sees) is the sort
//! permutation restricted to the matching rows, 4 bytes per row. With both a
//! filter and a sort active the session holds `order` (4 B/row), `view`
//! (4 B/row) and the mask (1 bit/row) on top of the rows; these are not
//! counted against the byte budgets.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use arrow::array::{ArrayRef, BooleanArray, RecordBatch, RecordBatchOptions, UInt32Array};
use arrow::compute::{concat, concat_batches, take, take_record_batch};
use arrow::datatypes::SchemaRef;

use crate::error::ViewerError;
use crate::filter::{evaluate_with_hook, Filter};
use crate::limits::{
    CHUNK_TARGET_BYTES, FIRST_CHUNK_ROWS, LOAD_ALL_BUDGET_BYTES, MAX_CHUNK_ROWS, OPEN_BUDGET_BYTES,
};
use crate::reader::{open_reader, FormatReader};
use crate::render::{render_for_display, render_for_display_within};
use crate::sort::{sorted_indices, Dir};

/// Rows rendered at a time when a page is built, so a sorted page never holds
/// a full-size copy of hundreds of huge rows.
const RENDER_ROWS: usize = 25;

/// What `open` reports about the file and the rows it loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenInfo {
    /// Wire name of the format.
    pub format: &'static str,
    /// `(name, type)` with a short readable Arrow type name.
    pub columns: Vec<(String, String)>,
    /// Total rows in the file, when known.
    pub rows: Option<u64>,
    /// Rows held in memory.
    pub loaded: usize,
    /// Loaded rows that match the active filter (`loaded` with no filter).
    pub matched: u64,
    /// The file has more rows than are loaded.
    pub capped: bool,
}

/// An open file: the reader, the rows loaded so far (capped by rows and by
/// bytes) and the current sort.
pub struct Session {
    reader: Box<dyn FormatReader>,
    data: RecordBatch,
    total: Option<u64>,
    capped: bool,
    /// Current sort, kept so it can be re-applied after more rows load.
    sort: Option<(String, Dir)>,
    /// Row order for `sort`; `None` is file order.
    order: Option<UInt32Array>,
    /// Active filters, kept so they are re-applied after more rows load.
    filters: Vec<Filter>,
    /// Match mask for `filters`, one entry per loaded row; `None` is no filter.
    mask: Option<BooleanArray>,
    /// Row indices of the view: `order` restricted to `mask`. `None` is every
    /// loaded row in file order.
    view: Option<UInt32Array>,
    /// Times a match mask was computed (test hook).
    evals: AtomicUsize,
    /// Times a sort permutation was computed (test hook).
    sorts: AtomicUsize,
    /// Most rows one `view_window` or `view_column_window` call returned since
    /// the last [`Session::reset_window_stats`] (test hook).
    window_rows_max: AtomicUsize,
    /// Rows all those calls returned together (test hook).
    window_rows_total: AtomicUsize,
    /// Called before each cancel poll of a mask evaluation (test hook).
    mask_hook: Mutex<Option<MaskHook>>,
    /// The path the file was opened from, as given.
    source: PathBuf,
}

/// A test hook called with the running poll count of a mask evaluation.
type MaskHook = Box<dyn FnMut(usize) + Send>;

/// The sort permutation restricted to the rows the mask keeps. With no mask
/// that is the permutation itself; with neither, `None` (file order).
fn build_view(
    rows: usize,
    order: &Option<UInt32Array>,
    mask: &Option<BooleanArray>,
) -> Result<Option<UInt32Array>, ViewerError> {
    let Some(mask) = mask else {
        return Ok(order.clone());
    };
    if u32::try_from(rows).is_err() {
        return Err(ViewerError::Io(format!("too many rows to filter: {rows}")));
    }
    let keep = |i: u32| mask.value(i as usize);
    Ok(Some(match order {
        None => (0..rows as u32).filter(|&i| keep(i)).collect(),
        Some(o) => o.values().iter().copied().filter(|&i| keep(i)).collect(),
    }))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ViewerError> {
    if cancel.load(Ordering::Relaxed) {
        Err(ViewerError::Cancelled)
    } else {
        Ok(())
    }
}

/// Reads rows `[start, start + want)` in chunks, stopping early once the
/// batches hold `byte_budget` bytes. Returns the batches and whether the file
/// has at least one more row after them. When the total is known that comes
/// from the count; otherwise one more row is read. Reading it would move a
/// sequential reader (Avro) past `start + got`, and the next `load_all` would
/// then decode the whole file again from the start.
///
/// The chunk size adapts: the first chunk is small, and each next one is sized
/// from the bytes per row just measured, so a file with huge cells is read a
/// few rows at a time and never decodes thousands of them in one call. Growth
/// is at most 8x per chunk. `row_bytes` is the bytes per row measured
/// before this call, if any. The budget can be overshot by at most one chunk.
fn read_chunks(
    reader: &mut dyn FormatReader,
    total: Option<u64>,
    start: usize,
    want: usize,
    byte_budget: usize,
    row_bytes: Option<usize>,
    cancel: &AtomicBool,
) -> Result<(Vec<RecordBatch>, bool), ViewerError> {
    let mut batches = Vec::new();
    let mut got = 0usize;
    let mut bytes = 0usize;
    // Seeded from what is already measured (rows held by an earlier call), so
    // a `load_all` does not restart with a blind first chunk.
    let mut chunk = match row_bytes {
        Some(b) => (CHUNK_TARGET_BYTES / b.max(1)).clamp(1, MAX_CHUNK_ROWS),
        None => FIRST_CHUNK_ROWS,
    };
    while got < want && bytes < byte_budget {
        check_cancel(cancel)?;
        let n = (want - got).min(chunk);
        let b = reader.read_range((start + got) as u64, n, cancel)?;
        if b.num_rows() == 0 {
            return Ok((batches, false));
        }
        let size = b.get_array_memory_size();
        let per_row = (size / b.num_rows()).max(1);
        chunk = (CHUNK_TARGET_BYTES / per_row)
            .clamp(1, MAX_CHUNK_ROWS)
            .min(chunk.saturating_mul(8));
        got += b.num_rows();
        bytes = bytes.saturating_add(size);
        batches.push(b);
    }
    // Stopped by the wanted count or by the byte budget: is there another row?
    if let Some(t) = total {
        return Ok((batches, ((start + got) as u64) < t));
    }
    check_cancel(cancel)?;
    let more = reader
        .read_range((start + got) as u64, 1, cancel)?
        .num_rows()
        > 0;
    Ok((batches, more))
}

/// Joins batches into one, a column at a time. Each column's source arrays
/// are released as soon as that column is joined, so peak memory is the
/// batches plus one extra column rather than a full second copy of the rows.
fn concat_columns(
    schema: &SchemaRef,
    batches: Vec<RecordBatch>,
) -> Result<RecordBatch, ViewerError> {
    let err = |e: arrow::error::ArrowError| ViewerError::Io(e.to_string());
    let rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    let mut by_col: Vec<Vec<ArrayRef>> =
        vec![Vec::with_capacity(batches.len()); schema.fields().len()];
    for b in batches {
        for (i, c) in b.columns().iter().enumerate() {
            by_col[i].push(c.clone());
        }
        // `b` drops here; the arrays live on only through `by_col`.
    }
    if rows == 0 {
        return Ok(RecordBatch::new_empty(schema.clone()));
    }
    let mut columns = Vec::with_capacity(by_col.len());
    for arrays in by_col {
        let refs: Vec<&dyn arrow::array::Array> = arrays.iter().map(|a| a.as_ref()).collect();
        columns.push(concat(&refs).map_err(err)?);
        // `arrays` drops at the end of the iteration.
    }
    // The row count is explicit so a schema with no columns keeps its rows.
    RecordBatch::try_new_with_options(
        schema.clone(),
        columns,
        &RecordBatchOptions::new().with_row_count(Some(rows)),
    )
    .map_err(err)
}

impl Session {
    /// Opens `path` and loads rows up to `cap_rows` and `OPEN_BUDGET_BYTES`.
    pub fn open(path: &Path, cap_rows: usize, cancel: &AtomicBool) -> Result<Session, ViewerError> {
        Self::open_limited(path, cap_rows, OPEN_BUDGET_BYTES, cancel)
    }

    /// Like [`Session::open`] with an explicit byte budget. Loading stops once
    /// the decoded rows reach `cap_bytes`; `info()` then has `capped = true`
    /// and `loaded` below the file's row count.
    pub fn open_limited(
        path: &Path,
        cap_rows: usize,
        cap_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<Session, ViewerError> {
        check_cancel(cancel)?;
        let mut reader = open_reader(path)?;
        let total = reader.scan_row_count()?;
        let schema = reader.schema();
        let (batches, more) =
            read_chunks(reader.as_mut(), total, 0, cap_rows, cap_bytes, None, cancel)?;
        let data = concat_columns(&schema, batches)?;
        Ok(Session {
            reader,
            data,
            total,
            capped: more,
            sort: None,
            order: None,
            filters: Vec::new(),
            mask: None,
            view: None,
            evals: AtomicUsize::new(0),
            sorts: AtomicUsize::new(0),
            window_rows_max: AtomicUsize::new(0),
            window_rows_total: AtomicUsize::new(0),
            mask_hook: Mutex::new(None),
            source: path.to_path_buf(),
        })
    }

    /// Format, columns and row counts of the open file.
    pub fn info(&self) -> OpenInfo {
        let schema = self.data.schema();
        OpenInfo {
            format: self.reader.format_name(),
            columns: schema
                .fields()
                .iter()
                .map(|f| (f.name().clone(), f.data_type().to_string()))
                .collect(),
            rows: self.total,
            loaded: self.data.num_rows(),
            matched: self.view_len() as u64,
            capped: self.capped,
        }
    }

    /// The path the file was opened from, as given to [`Session::open`].
    pub fn source_path(&self) -> &Path {
        &self.source
    }

    /// Rows in the current view: the matching rows, or every loaded row.
    pub fn view_len(&self) -> usize {
        self.view.as_ref().map_or(self.data.num_rows(), |v| v.len())
    }

    /// Times a match mask was computed since open (test hook).
    #[doc(hidden)]
    pub fn mask_evaluations(&self) -> usize {
        self.evals.load(Ordering::Relaxed)
    }

    /// Times a sort permutation was computed since open (test hook).
    #[doc(hidden)]
    pub fn sort_computations(&self) -> usize {
        self.sorts.load(Ordering::Relaxed)
    }

    /// `(most rows in one call, rows in all calls)` of `view_window` and
    /// `view_column_window` since open or the last reset (test hook).
    #[doc(hidden)]
    pub fn window_stats(&self) -> (usize, usize) {
        (
            self.window_rows_max.load(Ordering::Relaxed),
            self.window_rows_total.load(Ordering::Relaxed),
        )
    }

    /// Sets both [`Session::window_stats`] counters to zero (test hook).
    #[doc(hidden)]
    pub fn reset_window_stats(&self) {
        self.window_rows_max.store(0, Ordering::Relaxed);
        self.window_rows_total.store(0, Ordering::Relaxed);
    }

    fn count_window(&self, rows: usize) {
        self.window_rows_max.fetch_max(rows, Ordering::Relaxed);
        self.window_rows_total.fetch_add(rows, Ordering::Relaxed);
    }

    /// Installs a hook called before each cancel poll of every later mask
    /// evaluation, so a test can cancel at an exact point (test hook).
    #[doc(hidden)]
    pub fn set_mask_hook(&self, hook: Option<MaskHook>) {
        *self.mask_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// The only place a match mask is computed; counts each computation.
    /// An empty filter list is no mask.
    fn compute_mask(
        &self,
        data: &RecordBatch,
        filters: &[Filter],
        cancel: &AtomicBool,
    ) -> Result<Option<BooleanArray>, ViewerError> {
        if filters.is_empty() {
            return Ok(None);
        }
        self.evals.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.mask_hook.lock().unwrap_or_else(|e| e.into_inner());
        let mut noop = |_: usize| {};
        let hook: &mut dyn FnMut(usize) = match guard.as_mut() {
            Some(h) => h.as_mut(),
            None => &mut noop,
        };
        evaluate_with_hook(data, filters, cancel, hook).map(Some)
    }

    /// The only place a sort permutation is computed; counts each one.
    fn compute_order(
        &self,
        data: &RecordBatch,
        sort: &Option<(String, Dir)>,
    ) -> Result<Option<UInt32Array>, ViewerError> {
        match sort {
            None => Ok(None),
            Some((name, dir)) => {
                self.sorts.fetch_add(1, Ordering::Relaxed);
                sorted_indices(data, name, *dir).map(Some)
            }
        }
    }

    /// Keeps only rows matching every filter (AND); an empty list clears the
    /// filter. Returns the matched count. The sort is not redone. State is
    /// unchanged on error or cancel.
    pub fn filter(&mut self, filters: &[Filter], cancel: &AtomicBool) -> Result<u64, ViewerError> {
        check_cancel(cancel)?;
        let mask = self.compute_mask(&self.data, filters, cancel)?;
        let view = build_view(self.data.num_rows(), &self.order, &mask)?;
        self.filters = filters.to_vec();
        self.mask = mask;
        self.view = view;
        Ok(self.view_len() as u64)
    }

    /// Sorts by a column, or restores file order with `None`. The mask is not
    /// re-evaluated. On error the session keeps its previous order.
    pub fn sort(&mut self, col: Option<(&str, Dir)>) -> Result<(), ViewerError> {
        let sort = col.map(|(name, dir)| (name.to_string(), dir));
        let order = self.compute_order(&self.data, &sort)?;
        let view = build_view(self.data.num_rows(), &order, &self.mask)?;
        self.sort = sort;
        self.order = order;
        self.view = view;
        Ok(())
    }

    /// Typed rows `[offset, offset + limit)` of the current view (filter, then
    /// sort), clamped to the view length. Full values, no display rendering.
    pub fn view_window(&self, offset: usize, limit: usize) -> Result<RecordBatch, ViewerError> {
        let len = self.view_len();
        let start = offset.min(len);
        let end = offset.saturating_add(limit).min(len);
        self.count_window(end - start);
        match &self.view {
            None => Ok(self.data.slice(start, end - start)),
            Some(view) => {
                let idx = view.slice(start, end - start);
                // Indices come from this very batch, so they are in range.
                take_record_batch(&self.data, &idx)
                    .map_err(|e| ViewerError::Io(format!("could not gather the page rows: {e}")))
            }
        }
    }

    /// One column of the rows `[offset, offset + limit)` of the current view,
    /// with the same view semantics as [`Session::view_window`] but gathering
    /// only that column. An `Io` error when `column` is out of range.
    pub fn view_column_window(
        &self,
        column: usize,
        offset: u64,
        limit: u64,
    ) -> Result<ArrayRef, ViewerError> {
        if column >= self.data.num_columns() {
            return Err(ViewerError::Io(format!(
                "column index {column} is out of range ({} columns)",
                self.data.num_columns()
            )));
        }
        let len = self.view_len();
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(len);
        let end = usize::try_from(offset.saturating_add(limit))
            .unwrap_or(usize::MAX)
            .min(len);
        self.count_window(end - start);
        let col = self.data.column(column);
        match &self.view {
            None => Ok(col.slice(start, end - start)),
            Some(view) => take(col.as_ref(), &view.slice(start, end - start), None)
                .map_err(|e| ViewerError::Io(format!("could not gather the column rows: {e}"))),
        }
    }

    /// Rendered rows `[offset, offset + limit)` of the current view, with the page cut to `budget` bytes (the protocol
    /// passes `PAGE_BUDGET_BYTES`; long cells are cut shorter when the page is big). A typed `Io` error when the rows
    /// cannot be gathered or joined.
    ///
    /// Memory: pages are rendered 25 rows at a time at the full 10,000-char
    /// cell cap and joined before the budget cuts them, so the peak is about
    /// twice the uncut page (up to 500 rows x columns x 10,000 chars). The
    /// loaded rows are bigger than that and are already under the load
    /// budget, so the peak stays within a small multiple of it.
    pub fn try_page(
        &self,
        offset: usize,
        limit: usize,
        budget: usize,
    ) -> Result<RecordBatch, ViewerError> {
        let len = self.view_len();
        let start = offset.min(len);
        let end = offset.saturating_add(limit).min(len);
        let window = |from: usize, n: usize| self.view_window(from, n);
        // Render a few rows at a time: a sorted window is a copy, and a copy
        // of 500 rows of huge cells would be far larger than the rendered page.
        let mut parts = Vec::new();
        let mut at = start;
        while at < end {
            let n = (end - at).min(RENDER_ROWS);
            parts.push(render_for_display(&window(at, n)?));
            at += n;
        }
        let rendered = match parts.as_slice() {
            [] => render_for_display(&self.view_window(len, 0)?),
            [one] => one.clone(),
            many => concat_batches(&many[0].schema(), many)
                .map_err(|e| ViewerError::Io(format!("could not join the page rows: {e}")))?,
        };
        Ok(render_for_display_within(rendered, budget))
    }

    /// Loads rows past the current ones until `budget_rows` are loaded, the
    /// loaded data reaches `LOAD_ALL_BUDGET_BYTES`, or the file ends, then
    /// re-applies the sort and re-evaluates the filter over all loaded rows.
    /// Rows, sort order, mask, view and counts are unchanged on error or
    /// cancel.
    pub fn load_all(&mut self, budget_rows: usize, cancel: &AtomicBool) -> Result<(), ViewerError> {
        self.load_all_limited(budget_rows, LOAD_ALL_BUDGET_BYTES, cancel)
    }

    /// Like [`Session::load_all`] with an explicit byte budget for all loaded
    /// rows (those already held count against it). The active filter and sort
    /// survive; state is unchanged on error or cancel, as for `load_all`.
    pub fn load_all_limited(
        &mut self,
        budget_rows: usize,
        budget_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<(), ViewerError> {
        let have = self.data.num_rows();
        let held = self.data.get_array_memory_size();
        if !self.capped || budget_rows <= have || budget_bytes <= held {
            return Ok(());
        }
        let (batches, more) = read_chunks(
            self.reader.as_mut(),
            self.total,
            have,
            budget_rows - have,
            budget_bytes - held,
            (have > 0).then(|| held / have),
            cancel,
        )?;
        let schema = self.data.schema();
        let mut all = vec![self.data.clone()];
        all.extend(batches);
        let data = concat_columns(&schema, all)?;
        check_cancel(cancel)?;
        let order = self.compute_order(&data, &self.sort)?;
        // The mask is re-evaluated over all loaded rows on purpose: it is
        // O(N) and polls `cancel`, and nothing is committed until it is done.
        let mask = self.compute_mask(&data, &self.filters, cancel)?;
        let view = build_view(data.num_rows(), &order, &mask)?;
        self.data = data;
        self.order = order;
        self.mask = mask;
        self.view = view;
        self.capped = more;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::Int64Array;
    use arrow::datatypes::{DataType, Field, Schema};
    use std::sync::Arc;

    fn batch(schema: &SchemaRef, vals: &[i64]) -> RecordBatch {
        RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(Int64Array::from(vals.to_vec())) as ArrayRef],
        )
        .unwrap()
    }

    #[test]
    fn concat_columns_joins_in_order() {
        let schema: SchemaRef =
            Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, false)]));
        let out =
            concat_columns(&schema, vec![batch(&schema, &[1, 2]), batch(&schema, &[3])]).unwrap();
        assert_eq!(out.num_rows(), 3);
        let a = out.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
        assert_eq!(a.values().to_vec(), vec![1, 2, 3]);
    }

    #[test]
    fn concat_columns_without_batches_is_empty() {
        let schema: SchemaRef =
            Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, false)]));
        assert_eq!(concat_columns(&schema, vec![]).unwrap().num_rows(), 0);
    }

    #[test]
    fn concat_columns_keeps_rows_of_a_zero_column_schema() {
        let schema: SchemaRef = Arc::new(Schema::empty());
        let opts = RecordBatchOptions::new().with_row_count(Some(5));
        let b = RecordBatch::try_new_with_options(schema.clone(), vec![], &opts).unwrap();
        let c = RecordBatch::try_new_with_options(
            schema.clone(),
            vec![],
            &RecordBatchOptions::new().with_row_count(Some(3)),
        )
        .unwrap();
        let out = concat_columns(&schema, vec![b, c]).unwrap();
        assert_eq!(out.num_rows(), 8);
        assert_eq!(out.num_columns(), 0);
    }

    /// A reader over `n` rows that does not know its total, and counts reads.
    struct Fake {
        n: usize,
        schema: SchemaRef,
        reads: Vec<(u64, usize)>,
    }

    impl FormatReader for Fake {
        fn format_name(&self) -> &'static str {
            "fake"
        }
        fn schema(&self) -> SchemaRef {
            self.schema.clone()
        }
        fn row_count(&self) -> Option<u64> {
            None
        }
        fn read_range(
            &mut self,
            offset: u64,
            limit: usize,
            _cancel: &AtomicBool,
        ) -> Result<RecordBatch, ViewerError> {
            self.reads.push((offset, limit));
            let start = (offset as usize).min(self.n);
            let end = (start + limit).min(self.n);
            Ok(batch(
                &self.schema,
                &(start as i64..end as i64).collect::<Vec<_>>(),
            ))
        }
    }

    fn fake(n: usize) -> Fake {
        Fake {
            n,
            schema: Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, false)])),
            reads: vec![],
        }
    }

    fn rows(batches: &[RecordBatch]) -> usize {
        batches.iter().map(|b| b.num_rows()).sum()
    }

    #[test]
    fn unknown_total_probes_one_row_to_learn_if_more_follow() {
        let never = AtomicBool::new(false);
        // More rows than wanted: the probe finds one.
        let mut r = fake(10);
        let (b, more) = read_chunks(&mut r, None, 0, 4, usize::MAX, Some(8), &never).unwrap();
        assert_eq!((rows(&b), more), (4, true));
        assert_eq!(r.reads, vec![(0, 4), (4, 1)]);
        // Exactly as many as wanted: the probe finds none.
        let mut r = fake(4);
        let (b, more) = read_chunks(&mut r, None, 0, 4, usize::MAX, Some(8), &never).unwrap();
        assert_eq!((rows(&b), more), (4, false));
        // Fewer than wanted: the short read ends it without a probe.
        let mut r = fake(3);
        let (b, more) = read_chunks(&mut r, None, 0, 4, usize::MAX, Some(8), &never).unwrap();
        assert_eq!((rows(&b), more), (3, false));
        assert_eq!(r.reads.len(), 2);
    }

    #[test]
    fn the_first_chunk_is_one_row_until_a_row_size_is_known() {
        let never = AtomicBool::new(false);
        let mut r = fake(100);
        let (b, _) = read_chunks(&mut r, Some(100), 0, 100, usize::MAX, None, &never).unwrap();
        assert_eq!(rows(&b), 100);
        // 1 row, then 8x at most each time: 1, 8, 64, 27 left.
        assert_eq!(r.reads, vec![(0, 1), (1, 8), (9, 64), (73, 27)]);
    }

    #[test]
    fn known_total_needs_no_probe() {
        let never = AtomicBool::new(false);
        let mut r = fake(10);
        let (b, more) = read_chunks(&mut r, Some(10), 0, 4, usize::MAX, Some(8), &never).unwrap();
        assert_eq!((rows(&b), more), (4, true));
        assert_eq!(r.reads, vec![(0, 4)]);
        let (b, more) = read_chunks(&mut r, Some(10), 4, 6, usize::MAX, Some(8), &never).unwrap();
        assert_eq!((rows(&b), more), (6, false));
        assert_eq!(r.reads, vec![(0, 4), (4, 6)]);
    }

    #[test]
    fn a_cancelled_probe_is_cancelled() {
        let mut r = fake(10);
        let cancel = AtomicBool::new(true);
        assert_eq!(
            read_chunks(&mut r, None, 0, 4, usize::MAX, Some(8), &cancel).unwrap_err(),
            ViewerError::Cancelled
        );
    }
}
