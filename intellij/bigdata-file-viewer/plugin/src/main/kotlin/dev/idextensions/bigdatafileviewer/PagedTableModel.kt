package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.Disposable
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import java.text.NumberFormat
import java.util.Locale
import javax.swing.SwingUtilities
import javax.swing.table.AbstractTableModel

/**
 * Table model over a sidecar session that serves rows in pages of [PAGE_SIZE].
 *
 * Row count rule: the grid shows what the sidecar can serve, which is `info.loaded`. The footer total (`info.rows`)
 * is a claim of the file and is never trusted over it: when an uncapped file declares a different total than the
 * sidecar could read, the grid shows the loaded rows and [notice] says so. Clamped to Int.MAX_VALUE (a JTable limit);
 * page arithmetic is done in Long so the last page of such a table cannot overflow.
 *
 * Threading rule: all mutable state (page cache, in-flight, failed pages, generation, changing flag) is guarded by
 * one lock, so [getValueAt], [applySort] and [applyFilter] are safe from any thread (the JTable calls them on the EDT). Page
 * fetches, sorts and filters run on the coroutine scope given by the caller (the model does not assume a dispatcher) and
 * their results are applied on the EDT via `SwingUtilities.invokeLater` (works in unit tests without an
 * Application; flush with `PlatformTestUtil.dispatchAllEventsInIdeEventQueue()`). All table events fire on the EDT.
 *
 * [getValueAt] returns null while a page is missing and schedules its fetch once per page. Every sort or filter bumps
 * a generation; results of older generations are dropped. While a sort or filter runs, [getValueAt] returns null and
 * starts no fetches. A failed fetch is remembered and not retried until [retryFailedPages]. A failed sort or filter
 * leaves the previous order or filter (the sidecar keeps it) and is reported through [lastError]. Export does not go
 * through the model: it reads the sidecar's current view directly and the editor keeps the model idle meanwhile.
 */
internal class PagedTableModel(
    private val source: PageSource,
    private val info: OpenInfo,
    scope: CoroutineScope,
    initialSort: SortState = SortState(),
    initialFilter: FilterState = FilterState(),
) : AbstractTableModel(),
    Disposable {
    private val supervisor = SupervisorJob(scope.coroutineContext[Job])
    private val scope = CoroutineScope(scope.coroutineContext + supervisor)

    private val lock = Any()

    // Access-ordered LRU; guarded by [lock] (get() mutates it).
    private val cache = object : LinkedHashMap<Int, List<List<Any?>>>(32, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Int, List<List<Any?>>>?): Boolean = size > MAX_CACHED_PAGES
    }
    private val inFlight = HashMap<Int, Job>()
    private val failed = HashSet<Int>()
    private var generation = 0
    private var sorting = false
    private var sortJob: Job? = null
    private var sortState = initialSort
    private var filterState = initialFilter

    // Rows the grid shows: the filter's match count (info.matched equals info.loaded when no filter is active).
    private var matched = info.matched
    private var disposed = false

    private val _lastError = MutableStateFlow<ViewerException?>(null)
    val lastError: StateFlow<ViewerException?> = _lastError

    // initialSort: the sidecar session already holds this order (the model was rebuilt after load_all).
    private val _notice = MutableStateFlow<String?>(noticeFor(initialSort, initialFilter))
    val notice: StateFlow<String?> = _notice

    internal val cachedPageCount: Int get() = synchronized(lock) { cache.size }

    /** Rows that pass the filter; equals the loaded rows when no filter is active. */
    val matchedRows: Long get() = synchronized(lock) { matched }

    override fun getRowCount(): Int = synchronized(lock) { matched }.coerceIn(0, Int.MAX_VALUE.toLong()).toInt()

    override fun getColumnCount(): Int = info.columns.size

    override fun getColumnName(column: Int): String = info.columns[column].name

    // Computed once: JTable asks for the class of a column for every painted cell.
    private val columnClasses: List<Class<*>> = info.columns.map { columnClassFor(it.type) }

    override fun getColumnClass(columnIndex: Int): Class<*> = columnClasses[columnIndex]

    override fun getValueAt(rowIndex: Int, columnIndex: Int): Any? {
        if (rowIndex < 0 || rowIndex >= rowCount || columnIndex !in 0 until columnCount) return null
        val pageIndex = rowIndex / PAGE_SIZE
        synchronized(lock) {
            if (disposed || sorting) return null
            val page = cache[pageIndex]
            if (page != null) return page.getOrNull(rowIndex % PAGE_SIZE)?.getOrNull(columnIndex)
            if (pageIndex !in inFlight && pageIndex !in failed) startFetch(pageIndex)
            return null
        }
    }

    /** True when the page holding [row] is cached, so a null from [getValueAt] means a real null, not "still loading". */
    fun isRowLoaded(row: Int): Boolean = synchronized(lock) { !disposed && !sorting && cache.containsKey(row / PAGE_SIZE) }

    // Caller holds [lock].
    private fun startFetch(pageIndex: Int) {
        val gen = generation
        val job = scope.launch {
            val result = try {
                Result.success(source.page(pageIndex * PAGE_SIZE, PAGE_SIZE))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                Result.failure(e)
            }
            SwingUtilities.invokeLater { onPageResult(gen, pageIndex, result) }
        }
        inFlight[pageIndex] = job
    }

    private fun onPageResult(gen: Int, pageIndex: Int, result: Result<DecodedPage>) {
        synchronized(lock) {
            if (disposed || gen != generation) return // stale: a sort happened meanwhile
            inFlight.remove(pageIndex)
            val page = result.getOrNull()
            if (page == null) {
                failed += pageIndex
                _lastError.value = toViewerException(result.exceptionOrNull()!!)
                return
            }
            cache[pageIndex] = page.rows
        }
        fireRowsOfPage(pageIndex)
    }

    /** Fires an update for the rows of [pageIndex] that exist (Long arithmetic: the last page of a huge table cannot overflow). */
    private fun fireRowsOfPage(pageIndex: Int) {
        val first = pageIndex.toLong() * PAGE_SIZE
        val last = minOf(first + PAGE_SIZE - 1, rowCount - 1L)
        if (last >= first) fireTableRowsUpdated(first.toInt(), last.toInt())
    }

    /** Forgets failed pages so the next [getValueAt] fetches them again. */
    fun retryFailedPages() {
        val ranges = synchronized(lock) {
            if (failed.isEmpty()) return
            val r = failed.toList()
            failed.clear()
            _lastError.value = null
            r
        }
        SwingUtilities.invokeLater {
            for (p in ranges) fireRowsOfPage(p)
        }
    }

    /**
     * Sorts in the sidecar, drops the cache and any in-flight fetch, then fires `fireTableDataChanged` on the EDT.
     * [onDone] runs on the EDT after the table event with null on success or the failure (the old order is kept).
     * It does not run if a newer sort or filter superseded this one or the model was disposed.
     */
    fun applySort(state: SortState, onDone: (ViewerException?) -> Unit = {}) {
        val column = state.column?.let { info.columns[it].name }
        change(
            call = { source.sort(column, state.descending) },
            onSuccess = {
                sortState = state
                _notice.value = noticeFor(sortState, filterState)
            },
            onDone = onDone,
        )
    }

    /**
     * Filters in the sidecar like [applySort] sorts: same generation bump, same drop of pages and fetches. The row
     * count becomes the reply's `matched`. A failure keeps the previous filter (the sidecar keeps it) and is reported
     * through [lastError] and [onDone].
     */
    fun applyFilter(state: FilterState, onDone: (ViewerException?) -> Unit = {}) {
        val wire = state.toWire(info.columns.map { it.name })
        change(
            call = { source.filter(wire).matched },
            onSuccess = { rows ->
                matched = rows
                filterState = state
                _notice.value = noticeFor(sortState, filterState)
            },
            onDone = onDone,
        )
    }

    /**
     * Shared by sort and filter: supersedes any running change, drops cached pages, runs [call] on the scope and
     * applies the outcome on the EDT; [onSuccess] runs under the lock and only for the current generation.
     */
    private fun <T> change(call: suspend () -> T, onSuccess: (T) -> Unit, onDone: (ViewerException?) -> Unit) {
        val gen: Int
        synchronized(lock) {
            if (disposed) return
            gen = ++generation
            inFlight.values.forEach { it.cancel() }
            inFlight.clear()
            failed.clear()
            cache.clear()
            sorting = true
            sortJob?.cancel()
            sortJob = scope.launch {
                val result = try {
                    Result.success(call())
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Throwable) {
                    Result.failure(e)
                }
                SwingUtilities.invokeLater { onChangeResult(gen, result, onSuccess, onDone) }
            }
        }
    }

    private fun <T> onChangeResult(gen: Int, result: Result<T>, onSuccess: (T) -> Unit, onDone: (ViewerException?) -> Unit) {
        val error = result.exceptionOrNull()?.let { toViewerException(it) }
        synchronized(lock) {
            if (disposed || gen != generation) return
            sorting = false
            sortJob = null
            if (error == null) {
                _lastError.value = null
                onSuccess(result.getOrThrow())
            } else {
                _lastError.value = error
            }
        }
        fireTableDataChanged()
        onDone(error)
    }

    /** Thousands separators, as in the status bar. */
    private fun count(n: Long): String = NumberFormat.getIntegerInstance(Locale.US).format(n)

    private fun noticeFor(sort: SortState, filter: FilterState): String? {
        val what = listOfNotNull("filtered".takeIf { filter.active }, "sorted".takeIf { sort.column != null }).joinToString(" and ")
        val over = if (!info.capped || what.isEmpty()) {
            null
        } else {
            info.rows?.let { "$what over first ${count(info.loaded)} of ${count(it)} rows" }
                ?: "$what over first ${count(info.loaded)} rows"
        }
        val mismatch = if (!info.capped && info.rows != null && info.rows != info.loaded) {
            if (info.loaded < info.rows) {
                "file declares ${count(info.rows)} rows but only ${count(info.loaded)} could be read"
            } else {
                "file declares ${count(info.rows)} rows but ${count(info.loaded)} were read"
            }
        } else {
            null
        }
        return listOfNotNull(mismatch, over).joinToString("; ").ifEmpty { null }
    }

    private fun toViewerException(e: Throwable): ViewerException =
        e as? ViewerException ?: ViewerException(ErrorKind.IO, e.message ?: e.toString())

    /** Cancels in-flight work; later results are ignored. */
    override fun dispose() {
        synchronized(lock) {
            disposed = true
            cache.clear()
            inFlight.clear()
        }
        supervisor.cancel()
    }

    companion object {
        const val PAGE_SIZE = 500
        const val MAX_CACHED_PAGES = 20

        private val INTEGER_TYPE = Regex("U?Int(8|16|32|64)")
        private val FLOAT_TYPE = Regex("Float(16|32|64)")

        /** Maps the sidecar's Arrow type name (Rust `DataType` display, e.g. `Int64`, `Float32`, `Boolean`). */
        fun columnClassFor(arrowType: String): Class<*> = when {
            arrowType == "Boolean" -> Boolean::class.javaObjectType

            // A UInt64 above Long.MAX_VALUE arrives as BigInteger, so that column is a Number column, not a Long one.
            arrowType == "UInt64" -> Number::class.java

            INTEGER_TYPE.matches(arrowType) -> Long::class.javaObjectType

            FLOAT_TYPE.matches(arrowType) -> Double::class.javaObjectType

            else -> String::class.java
        }
    }
}
