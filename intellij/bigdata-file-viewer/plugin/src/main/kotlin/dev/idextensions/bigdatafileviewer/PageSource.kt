package dev.idextensions.bigdatafileviewer

/** What [PagedTableModel] needs from the sidecar; [SidecarClient] implements it, tests use a fake. */
internal interface PageSource {
    suspend fun page(offset: Int, limit: Int): DecodedPage

    /** Sorts all loaded rows by [column] (null clears the sort). */
    suspend fun sort(column: String?, desc: Boolean)

    /** Keeps only the loaded rows that match every filter (AND); an empty list clears the filter. */
    suspend fun filter(filters: List<ColumnFilter>): FilterResult
}

/** Filter operators; [wire] is the operator name the sidecar's `Op::from_wire` accepts. */
internal enum class FilterOp(val wire: String) {
    CONTAINS("contains"),
    NOT_CONTAINS("not_contains"),
    EQUALS("equals"),
    NOT_EQUALS("not_equals"),
    STARTS_WITH("starts_with"),
    ENDS_WITH("ends_with"),
    LT("lt"),
    LE("le"),
    GT("gt"),
    GE("ge"),
    BETWEEN("between"),
    IS_NULL("is_null"),
    NOT_NULL("not_null"),
    IS_TRUE("is_true"),
    IS_FALSE("is_false"),
}

/** One condition on one column; [value] and [value2] are always text, the sidecar parses them for the column type. */
internal data class ColumnFilter(
    val column: String,
    val op: FilterOp,
    val value: String? = null,
    val value2: String? = null,
    val ignoreCase: Boolean = false,
)

/** Reply of `filter`: rows matching the filters and rows loaded in all. */
internal data class FilterResult(val matched: Long, val loaded: Long)

/** Export formats; [wire] is the name the sidecar's `Format::from_wire` accepts. */
internal enum class ExportFormat(val wire: String) {
    CSV("csv"),
    JSON("json"),
    SQL_MULTI("sql_multi"),
    SQL_SINGLE("sql_single"),
}

/**
 * Options of an `export` or `export_text` request. [rowHeader] and [transpose] are CSV only (the sidecar refuses them
 * for other formats); [tableName] null lets the sidecar use the open file's name stem; [rowsPerStatement] is for
 * [ExportFormat.SQL_MULTI] (1 to 100,000).
 */
internal data class ExportOptions(
    val header: Boolean = true,
    val rowHeader: Boolean = false,
    val transpose: Boolean = false,
    val neutraliseFormulas: Boolean = true,
    val tableName: String? = null,
    val rowsPerStatement: Int = 1000,
)

/** Reply of `export`: rows written and the size of the written file in bytes. */
internal data class ExportResult(val rows: Long, val bytes: Long)

/** Reply of `export_text`: the text, and whether rows were left out or it was cut at the byte cap. */
internal data class ExportText(val text: String, val truncated: Boolean)
