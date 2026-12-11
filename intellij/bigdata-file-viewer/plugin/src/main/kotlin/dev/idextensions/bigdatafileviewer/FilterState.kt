package dev.idextensions.bigdatafileviewer

/**
 * Immutable filter selection of the grid: at most one [ColumnFilter] per model column index. The filters combine with
 * AND. The stored [ColumnFilter.column] is a placeholder; [toWire] fills in the real column names.
 */
internal data class FilterState(val filters: Map<Int, ColumnFilter> = emptyMap()) {
    val active: Boolean get() = filters.isNotEmpty()

    /** Sets (or, with a null [f], removes) the filter of [column]. */
    fun with(column: Int, f: ColumnFilter?): FilterState = FilterState(if (f == null) filters - column else filters + (column to f))

    /** The filters in column order for the sidecar, each naming its column by [columnNames]`[index]`. */
    fun toWire(columnNames: List<String>): List<ColumnFilter> =
        filters.toSortedMap().map { (column, f) -> f.copy(column = columnNames[column]) }
}
