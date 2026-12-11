package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.withContext
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import javax.swing.event.TableModelEvent
import javax.swing.event.TableModelListener

private class FakeSource : PageSource {
    val pageCalls = CopyOnWriteArrayList<Int>()
    val sortCalls = CopyOnWriteArrayList<Pair<String?, Boolean>>()
    val filterCalls = CopyOnWriteArrayList<List<ColumnFilter>>()

    /** When set, page() waits for it (uncancellable, so a stale result can arrive after a sort). */
    @Volatile var pageGate: CompletableDeferred<Unit>? = null

    @Volatile var failPages = false

    @Volatile var failSort = false

    @Volatile var sorted = false

    @Volatile var failFilter = false

    /** Rows the fake reports as matching a non-empty filter; an empty filter matches everything (100,000). */
    @Volatile var filterMatches = 7L

    override suspend fun page(offset: Int, limit: Int): DecodedPage {
        pageCalls += offset
        val tag = if (sorted) "fresh" else "stale"
        val rows = (offset until offset + limit).map { listOf<Any?>(it.toLong(), "$tag$it") }
        pageGate?.let { g -> withContext(NonCancellable) { g.await() } }
        if (failPages) throw ViewerException(ErrorKind.IO, "boom")
        return DecodedPage(listOf("id", "name"), rows)
    }

    override suspend fun sort(column: String?, desc: Boolean) {
        sortCalls += column to desc
        if (failSort) throw ViewerException(ErrorKind.IO, "sort boom")
        sorted = true
    }

    override suspend fun filter(filters: List<ColumnFilter>): FilterResult {
        filterCalls += filters
        if (failFilter) throw ViewerException(ErrorKind.IO, "filter boom")
        sorted = true // pages after a filter are "fresh"
        return FilterResult(if (filters.isEmpty()) 100_000 else filterMatches, 100_000)
    }
}

class PagedTableModelTest : BasePlatformTestCase() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val source = FakeSource()
    private val events = CopyOnWriteArrayList<TableModelEvent>()
    private val models = mutableListOf<PagedTableModel>()

    override fun tearDown() {
        try {
            models.forEach { it.dispose() }
            scope.cancel()
        } finally {
            super.tearDown()
        }
    }

    private val columns = listOf(ColumnInfo("id", "Int64"), ColumnInfo("name", "Utf8"))

    private fun model(rows: Long? = 100_000, loaded: Long = 100_000, capped: Boolean = false): PagedTableModel =
        PagedTableModel(source, OpenInfo("parquet", columns, rows, loaded, capped), scope).also {
            it.addTableModelListener(TableModelListener { e -> events += e })
            models += it
        }

    /** Pumps the EDT queue until [cond] holds; fails after 10 s. No fixed sleeps. */
    private fun await(what: String, cond: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (cond()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.onSpinWait()
        }
    }

    private fun loadPage(m: PagedTableModel, page: Int) {
        val row = page * PagedTableModel.PAGE_SIZE
        await("page $page") { m.getValueAt(row, 0) != null }
    }

    private fun dataChanged() = events.count { it.firstRow == 0 && it.lastRow == Int.MAX_VALUE }

    fun `test row_count_uses_loaded_when_total_unknown`() {
        assertEquals(1234, model(rows = null, loaded = 1234, capped = false).rowCount)
        assertEquals(1234, model(rows = null, loaded = 1234, capped = true).rowCount)
    }

    fun `test row_count_is_what_the_sidecar_loaded_never_the_declared_total`() {
        assertEquals(1000, model(rows = 5000, loaded = 1000, capped = false).rowCount)
        assertEquals(1000, model(rows = 5000, loaded = 1000, capped = true).rowCount)
        assertEquals(1, model(rows = Long.MAX_VALUE, loaded = 1, capped = false).rowCount)
        assertEquals(Int.MAX_VALUE, model(rows = null, loaded = Long.MAX_VALUE, capped = true).rowCount)
    }

    fun `test columns_come_from_info`() {
        val m = model()
        assertEquals(2, m.columnCount)
        assertEquals("name", m.getColumnName(1))
    }

    fun `test column_class_mapping`() {
        assertEquals(Boolean::class.javaObjectType, PagedTableModel.columnClassFor("Boolean"))
        for (t in listOf("Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32")) {
            assertEquals(t, Long::class.javaObjectType, PagedTableModel.columnClassFor(t))
        }
        // UInt64 cells above Long.MAX_VALUE are BigInteger, so the column is only promised to be a Number.
        assertEquals(Number::class.java, PagedTableModel.columnClassFor("UInt64"))
        for (t in listOf("Float16", "Float32", "Float64")) {
            assertEquals(t, Double::class.javaObjectType, PagedTableModel.columnClassFor(t))
        }
        for (t in listOf("Utf8", "LargeUtf8", "Decimal128(10, 2)", "Timestamp(Microsecond, None)", "List(Int32)")) {
            assertEquals(t, String::class.java, PagedTableModel.columnClassFor(t))
        }
        val m = model()
        assertEquals(Long::class.javaObjectType, m.getColumnClass(0))
        assertEquals(String::class.java, m.getColumnClass(1))
        assertEquals(Number::class.java, PagedTableModel.columnClassFor("UInt64"))
        assertEquals(Long::class.javaObjectType, PagedTableModel.columnClassFor("UInt16"))
        assertEquals(Double::class.javaObjectType, PagedTableModel.columnClassFor("Float32"))
        assertEquals(String::class.java, PagedTableModel.columnClassFor("Int128"))
    }

    fun `test a file that holds more rows than it declares gets a matching notice`() {
        val m = model(rows = 5, loaded = 8, capped = false)
        assertEquals("file declares 5 rows but 8 were read", m.notice.value)
    }

    fun `test missing_page_is_fetched_once`() {
        val gate = CompletableDeferred<Unit>()
        source.pageGate = gate
        val m = model()
        val start = CountDownLatch(1)
        val threads = (1..8).map {
            Thread {
                start.await()
                repeat(50) { i -> assertNull(m.getValueAt(i, 1)) }
            }.also { it.start() }
        }
        start.countDown()
        threads.forEach { it.join(10_000) }
        assertNull(m.getValueAt(3, 1))
        gate.complete(Unit)
        loadPage(m, 0)
        assertEquals("stale3", m.getValueAt(3, 1))
        assertEquals(listOf(0), source.pageCalls.toList())
        assertTrue(events.any { it.type == TableModelEvent.UPDATE && it.firstRow == 0 && it.lastRow == 499 })
    }

    fun `test lru_keeps_at_most_20_pages`() {
        val m = model()
        for (p in 0 until 25) loadPage(m, p)
        assertEquals(20, m.cachedPageCount)
        // page 0 was evicted: null again, refetched on demand
        assertNull(m.getValueAt(0, 0))
        loadPage(m, 0)
        assertEquals(2, source.pageCalls.count { it == 0 })
        assertEquals(20, m.cachedPageCount)
    }

    fun `test failed_page_does_not_refetch_in_loop`() {
        source.failPages = true
        val m = model()
        assertNull(m.getValueAt(0, 0))
        await("error") { m.lastError.value != null }
        assertEquals(ErrorKind.IO, m.lastError.value!!.kind)
        repeat(20) { assertNull(m.getValueAt(1, 0)) }
        PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
        assertEquals(1, source.pageCalls.size)
        assertTrue(events.isEmpty())

        source.failPages = false
        m.retryFailedPages()
        assertNull(m.lastError.value)
        loadPage(m, 0)
        assertEquals(2, source.pageCalls.size)
        assertEquals("stale0", m.getValueAt(0, 1))
    }

    fun `test apply_sort_clears_cache_and_fires_data_changed`() {
        val m = model()
        loadPage(m, 0)
        assertEquals("stale0", m.getValueAt(0, 1))
        m.applySort(SortState(1, true))
        assertNull(m.getValueAt(0, 1)) // sorting: no value, no fetch
        await("data changed") { dataChanged() == 1 }
        assertEquals(listOf<Pair<String?, Boolean>>("name" to true), source.sortCalls.toList())
        assertEquals(0, m.cachedPageCount)
        assertEquals(1, source.pageCalls.size) // nothing fetched while sorting
        loadPage(m, 0)
        assertEquals("fresh0", m.getValueAt(0, 1))
        assertEquals(2, source.pageCalls.size)
    }

    fun `test stale_page_after_sort_is_dropped`() {
        val gate = CompletableDeferred<Unit>()
        source.pageGate = gate
        val m = model()
        assertNull(m.getValueAt(0, 1))
        await("fetch started") { source.pageCalls.size == 1 }
        m.applySort(SortState(0, false))
        await("sort done") { dataChanged() == 1 }
        gate.complete(Unit) // the old fetch now returns "stale" rows
        assertNull(m.getValueAt(0, 1)) // new generation: refetch
        await("fresh page") { m.getValueAt(0, 1) != null }
        assertEquals("fresh0", m.getValueAt(0, 1))
    }

    fun `test failed_sort_keeps_previous_order_and_reports_error`() {
        source.failSort = true
        val m = model(rows = 2000, loaded = 1000, capped = true)
        m.applySort(SortState(0, false))
        await("data changed") { dataChanged() == 1 }
        assertEquals("sort boom", m.lastError.value!!.message)
        assertNull(m.notice.value)
    }

    fun `test notice_shown_only_when_capped_and_sorted`() {
        val capped = model(rows = 2000, loaded = 1000, capped = true)
        assertNull(capped.notice.value)
        capped.applySort(SortState(0, false))
        await("notice") { capped.notice.value != null }
        assertEquals("sorted over first 1,000 of 2,000 rows", capped.notice.value)
        capped.applySort(SortState())
        await("notice cleared") { capped.notice.value == null }

        val unknownTotal = model(rows = null, loaded = 1000, capped = true)
        unknownTotal.applySort(SortState(1, true))
        await("notice") { unknownTotal.notice.value != null }
        assertEquals("sorted over first 1,000 rows", unknownTotal.notice.value)

        val uncapped = model(rows = 2000, loaded = 2000, capped = false)
        uncapped.applySort(SortState(0, false))
        await("sorted") { dataChanged() >= 1 }
        assertNull(uncapped.notice.value)
    }

    private val nameFilter = FilterState().with(1, ColumnFilter("", FilterOp.CONTAINS, "a"))

    fun `test apply_filter_drops_stale_pages_and_takes_the_row_count_from_matched`() {
        val gate = CompletableDeferred<Unit>()
        source.pageGate = gate
        val m = model()
        assertNull(m.getValueAt(0, 1))
        await("fetch started") { source.pageCalls.size == 1 }
        var done: ViewerException? = ViewerException(ErrorKind.IO, "unset")
        m.applyFilter(nameFilter) { done = it }
        assertNull(m.getValueAt(0, 1)) // filtering: no value, no fetch
        await("filter done") { dataChanged() == 1 }
        assertNull(done)
        assertEquals(listOf(listOf(ColumnFilter("name", FilterOp.CONTAINS, "a"))), source.filterCalls.toList())
        assertEquals(7, m.rowCount)
        assertEquals(7L, m.matchedRows)
        gate.complete(Unit) // the pre-filter fetch returns "stale" rows now
        source.pageGate = null
        await("fresh page") { m.getValueAt(0, 1) != null }
        assertEquals("fresh0", m.getValueAt(0, 1))
        assertNull(m.getValueAt(7, 1)) // beyond the matched rows
    }

    fun `test failed_filter_keeps_the_previous_row_count_and_reports_the_error`() {
        val m = model()
        m.applyFilter(nameFilter)
        await("filtered") { dataChanged() == 1 }
        assertEquals(7, m.rowCount)
        source.failFilter = true
        var done: ViewerException? = null
        m.applyFilter(FilterState().with(0, ColumnFilter("", FilterOp.IS_NULL))) { done = it }
        await("failed") { dataChanged() == 2 }
        assertEquals("filter boom", done!!.message)
        assertEquals("filter boom", m.lastError.value!!.message)
        assertEquals(7, m.rowCount)
    }

    fun `test clearing_the_filter_restores_the_row_count`() {
        val m = model()
        m.applyFilter(nameFilter)
        await("filtered") { dataChanged() == 1 }
        m.applyFilter(FilterState())
        await("cleared") { dataChanged() == 2 }
        assertEquals(100_000, m.rowCount)
        assertEquals(listOf<ColumnFilter>(), source.filterCalls.last())
    }

    fun `test an initial filter and matched count from info are used as is`() {
        val info = OpenInfo("parquet", columns, 100, 100, false, matched = 12)
        val m = PagedTableModel(source, info, scope, SortState(), nameFilter).also { models += it }
        assertEquals(12, m.rowCount)
    }

    fun `test notice_strings_for_filter_sort_both_capped_and_uncapped`() {
        val capped = model(rows = 2000, loaded = 1000, capped = true)
        capped.applyFilter(nameFilter)
        await("filtered") { capped.notice.value != null }
        assertEquals("filtered over first 1,000 of 2,000 rows", capped.notice.value)
        capped.applySort(SortState(0, false))
        await("both") { capped.notice.value == "filtered and sorted over first 1,000 of 2,000 rows" }
        capped.applyFilter(FilterState())
        await("sort only") { capped.notice.value == "sorted over first 1,000 of 2,000 rows" }

        val unknownTotal = model(rows = null, loaded = 1000, capped = true)
        unknownTotal.applyFilter(nameFilter)
        await("no total") { unknownTotal.notice.value != null }
        assertEquals("filtered over first 1,000 rows", unknownTotal.notice.value)

        val uncapped = model(rows = 2000, loaded = 2000, capped = false)
        uncapped.applyFilter(nameFilter)
        await("filtered") { uncapped.matchedRows == 7L }
        uncapped.applySort(SortState(0, false))
        await("sorted") { dataChanged() >= 2 }
        assertNull(uncapped.notice.value)
    }

    fun `test an uncapped file that declares more rows than it holds shows the loaded rows and says so`() {
        val m = model(rows = 1_000_000, loaded = 10, capped = false)
        assertEquals(10, m.rowCount)
        assertEquals("file declares 1,000,000 rows but only 10 could be read", m.notice.value)
        assertEquals(
            "10 rows loaded (file declares 1,000,000)",
            StatusBarPanel.rowsText(OpenInfo("parquet", columns, 1_000_000, 10, false)),
        )
        val consistent = model(rows = 10, loaded = 10, capped = false)
        assertNull(consistent.notice.value)
    }

    fun `test the last page of a table near Int MAX does not overflow and still repaints`() {
        val rowsTotal = Int.MAX_VALUE.toLong() + 1000 // clamped to Int.MAX_VALUE
        val source = object : PageSource {
            override suspend fun page(offset: Int, limit: Int) = DecodedPage(listOf("id", "name"), List(limit) { listOf<Any?>(1L, "x") })

            override suspend fun sort(column: String?, desc: Boolean) {}

            override suspend fun filter(filters: List<ColumnFilter>) = FilterResult(0, 0)
        }
        val m = PagedTableModel(source, OpenInfo("parquet", columns, rowsTotal, rowsTotal, true), scope)
        models += m
        m.addTableModelListener(TableModelListener { e -> events += e })
        assertEquals(Int.MAX_VALUE, m.rowCount)
        val lastRow = Int.MAX_VALUE - 1
        await("last page loaded") { m.getValueAt(lastRow, 0) != null }
        val ev = events.last()
        assertEquals(lastRow, ev.lastRow)
        assertTrue("first row of the event is not negative: ${ev.firstRow}", ev.firstRow in 0..lastRow)
    }

    fun `test column classes follow the arrow type names`() {
        val m = model()
        assertEquals(Long::class.javaObjectType, m.getColumnClass(0))
        assertEquals(String::class.java, m.getColumnClass(1))
    }
}
