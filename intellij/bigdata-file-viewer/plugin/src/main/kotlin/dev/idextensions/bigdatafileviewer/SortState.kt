package dev.idextensions.bigdatafileviewer

/**
 * Immutable sort selection of the grid: [column] is the model column index (null means unsorted).
 * Clicking a header cycles ascending, descending, off for the same column; another column starts ascending.
 */
internal data class SortState(val column: Int? = null, val descending: Boolean = false) {
    fun click(column: Int): SortState = when {
        this.column != column -> SortState(column, false)
        !descending -> SortState(column, true)
        else -> SortState()
    }
}
