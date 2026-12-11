//! Stable column sort that produces a permutation instead of a sorted copy.
//!
//! Sorting runs on the typed values, so decimals, dates and timestamps order
//! numerically. Floats follow the IEEE total order: ascending -inf, numbers,
//! +inf, NaN; descending is the reverse. Nulls are last in both directions.
//! Types without a sort kernel (struct, list, map, union) sort by their
//! rendered text.

use arrow::array::{Array, ArrayRef, RecordBatch, UInt32Array};
use arrow::compute::{lexsort_to_indices, SortColumn, SortOptions};
use arrow::datatypes::DataType;

use crate::error::ViewerError;
use crate::render::render_for_display;

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Smallest first.
    Asc,
    /// Largest first.
    Desc,
}

/// True for the types the Arrow sort kernel cannot order.
fn sorts_by_text(dt: &DataType) -> bool {
    matches!(
        dt,
        DataType::Struct(_)
            | DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::ListView(_)
            | DataType::LargeListView(_)
            | DataType::Map(_, _)
            | DataType::Union(_, _)
            | DataType::RunEndEncoded(_, _)
    )
}

/// Row indices of `batch` ordered by `column`. Stable: equal values keep
/// their file order in both directions. Unknown column is `ViewerError::Io`.
pub fn sorted_indices(
    batch: &RecordBatch,
    column: &str,
    dir: Dir,
) -> Result<UInt32Array, ViewerError> {
    let pos = batch
        .schema()
        .index_of(column)
        .map_err(|_| ViewerError::Io(format!("unknown column: {column}")))?;
    let n = batch.num_rows();
    if u32::try_from(n).is_err() {
        return Err(ViewerError::Io(format!("too many rows to sort: {n}")));
    }
    let mut values: ArrayRef = batch.column(pos).clone();
    if sorts_by_text(values.data_type()) {
        let single = batch
            .project(&[pos])
            .map_err(|e| ViewerError::Io(e.to_string()))?;
        values = render_for_display(&single).column(0).clone();
    }
    // The row number as a second key makes the sort stable, in both directions.
    let row_no: ArrayRef = std::sync::Arc::new(UInt32Array::from_iter_values(0..n as u32));
    let keys = [
        SortColumn {
            values,
            options: Some(SortOptions {
                descending: dir == Dir::Desc,
                nulls_first: false,
            }),
        },
        SortColumn {
            values: row_no,
            options: Some(SortOptions {
                descending: false,
                nulls_first: false,
            }),
        },
    ];
    lexsort_to_indices(&keys, None).map_err(|e| ViewerError::Io(e.to_string()))
}
