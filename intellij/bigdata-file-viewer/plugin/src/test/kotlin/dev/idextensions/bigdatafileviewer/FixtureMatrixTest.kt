package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.math.BigInteger
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit

/**
 * Format and type matrix through the real debug sidecar binary: every file in `fixtures/` is opened with a
 * [SidecarClient]; every readable one is read through a [PagedTableModel]; then every column is sorted ascending,
 * descending and off. The sidecar's own Rust tests pin the same ground at the reader level; this is the Kotlin
 * side of the wire (Arrow decoding, paging, sort commands).
 *
 * Sort rules asserted per column: the result is a permutation of the file's rows; nulls come last; rows with equal
 * keys keep their file order (stable); typed keys (integers, floats, booleans, Utf8) are monotonic; off restores file order.
 * Columns the sidecar renders as text (decimal, timestamp, ...) sort by their typed value, so for them only the
 * permutation, nulls-last and "off" rules are checked.
 */
class FixtureMatrixTest : BasePlatformTestCase() {
    private val clients = mutableListOf<SidecarClient>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    override fun tearDown() {
        try {
            scope.cancel()
            clients.forEach { it.dispose() }
        } finally {
            super.tearDown()
        }
    }

    private fun fixture(name: String): Path = Paths.get("..", "fixtures", name).toAbsolutePath().normalize()

    private fun <T> io(block: suspend () -> T): T = runBlocking(Dispatchers.IO) { withTimeout(60_000) { block() } }

    private fun newClient(): SidecarClient =
        runBlocking(Dispatchers.IO) { SidecarClient(Paths.get(System.getProperty("bdfv.sidecar.path"))) }.also { clients += it }

    private class Opened(val client: SidecarClient, val info: OpenInfo)

    private fun open(name: String): Opened {
        val c = newClient()
        return Opened(c, io { c.open(fixture(name).toString()) })
    }

    private fun readAll(o: Opened): List<List<Any?>> = io {
        val rows = mutableListOf<List<Any?>>()
        var offset = 0
        while (offset < o.info.loaded) {
            val page = o.client.page(offset, PagedTableModel.PAGE_SIZE)
            if (page.rows.isEmpty()) break
            rows.addAll(page.rows)
            offset += page.rows.size
        }
        rows
    }

    private fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (condition()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(5)
        }
    }

    private val readable = listOf(
        "flat",
        "nested",
        "nullable",
        "logical",
        "types",
        "zstd",
    ).flatMap { listOf("$it.parquet", "$it.avro") }.filter { fixture(it).toFile().exists() }

    fun `test every_fixture_in_the_directory_is_covered_by_this_matrix`() {
        val known = readable.toSet() + setOf(
            "corrupt.parquet",
            "unsupported_codec.parquet",
            "empty.parquet",
            "empty.avro",
        )
        val actual = fixture(".").toFile().list()!!.toSet()
        assertEquals("fixtures/ and the matrix list differ", actual.sorted(), known.sorted())
    }

    fun `test unreadable_fixtures_fail_with_the_typed_kind`() {
        val expected = mapOf(
            "corrupt.parquet" to ErrorKind.CORRUPT,
            "unsupported_codec.parquet" to ErrorKind.UNSUPPORTED_CODEC,
            "empty.parquet" to ErrorKind.EMPTY,
            "empty.avro" to ErrorKind.EMPTY,
        )
        for ((name, kind) in expected) {
            val c = newClient()
            val e = try {
                io { c.open(fixture(name).toString()) }
                fail("$name should not open")
                return
            } catch (e: ViewerException) {
                e
            }
            assertEquals("$name: ${e.message}", kind, e.kind)
            assertFalse("$name: message must not be blank", e.message.isNullOrBlank())
        }
    }

    fun `test model_values_equal_the_pages_for_every_readable_fixture`() {
        for (name in readable) {
            val o = open(name)
            val rows = readAll(o)
            assertEquals("$name rows", o.info.loaded.toInt(), rows.size)
            val model = PagedTableModel(o.client, o.info, scope)
            try {
                assertEquals(name, rows.size, model.rowCount)
                assertEquals(name, o.info.columns.map { it.name }, (0 until model.columnCount).map { model.getColumnName(it) })
                waitUntil("$name first page") {
                    model.getValueAt(0, 0)
                    model.isRowLoaded(0)
                }
                for (r in rows.indices) {
                    for (c in o.info.columns.indices) {
                        assertEquals("$name cell ($r,$c)", rows[r][c], model.getValueAt(r, c))
                    }
                }
            } finally {
                model.dispose()
            }
        }
    }

    fun `test value_classes_follow_the_declared_column_types`() {
        for (name in readable) {
            val o = open(name)
            val rows = readAll(o)
            o.info.columns.forEachIndexed { c, col ->
                val cls = PagedTableModel.columnClassFor(col.type)
                for (row in rows) {
                    val v = row[c] ?: continue
                    val ok = cls.isInstance(v)
                    assertTrue("$name.${col.name} (${col.type}) holds ${v.javaClass.simpleName}", ok)
                }
            }
        }
    }

    fun `test sort_every_column_ascending_descending_and_off`() {
        var sorts = 0
        var reordered = 0
        for (name in readable) {
            val o = open(name)
            val original = readAll(o)
            if (original.isEmpty()) continue
            for ((c, col) in o.info.columns.withIndex()) {
                for (desc in listOf(false, true)) {
                    io { o.client.sort(col.name, desc) }
                    val sorted = readAll(o)
                    check("$name ${col.name} ${if (desc) "desc" else "asc"}", original, sorted, c, col.type, desc)
                    if (sorted != original) reordered++
                    sorts++
                }
                io { o.client.sort(null, false) }
                assertEquals("$name ${col.name}: off restores file order", original, readAll(o))
            }
        }
        assertTrue("sorted $sorts columns", sorts > 100)
        assertTrue("sorting must change the order somewhere ($reordered)", reordered > 20)
    }

    fun `test sort_through_the_model_matches_the_pages`() {
        for (name in listOf("flat.parquet", "types.parquet", "types.avro")) {
            val o = open(name)
            val original = readAll(o)
            val model = PagedTableModel(o.client, o.info, scope)
            try {
                for (c in o.info.columns.indices) {
                    var done = false
                    model.applySort(SortState(c, true)) { e ->
                        assertNull(e)
                        done = true
                    }
                    waitUntil("$name sort $c") { done }
                    waitUntil("$name page") {
                        model.getValueAt(0, 0)
                        model.isRowLoaded(0)
                    }
                    val direct = readAll(o)
                    for (r in direct.indices) assertEquals("$name col $c row $r", direct[r][c], model.getValueAt(r, c))
                    done = false
                    model.applySort(SortState()) { done = true }
                    waitUntil("$name off") { done }
                    waitUntil("$name page off") {
                        model.getValueAt(0, 0)
                        model.isRowLoaded(0)
                    }
                    assertEquals(name, original[0][c], model.getValueAt(0, c))
                }
            } finally {
                model.dispose()
            }
        }
    }

    fun `test uint64_above_long_max_reaches_the_model_as_the_exact_number`() {
        val c = newClient()
        val file = Paths.get("src", "test", "resources", "u64-above-i64-max.parquet").toAbsolutePath().toString()
        val info = io { c.open(file) }
        assertEquals("UInt64", info.columns[1].type)
        val rows = io { c.page(0, 500) }.rows
        assertEquals(listOf<Any?>(1L, BigInteger("18446744073709551615"), null), rows.map { it[1] })
        io { c.sort("big_u64", true) }
        // The sidecar sorts the unsigned value: 2^64-1 first, then 1, null last.
        assertEquals(listOf<Any?>(BigInteger("18446744073709551615"), 1L, null), io { c.page(0, 500) }.rows.map { it[1] })
    }

    // ---- assertions ---------------------------------------------------------------------------------------------

    private fun check(label: String, original: List<List<Any?>>, sorted: List<List<Any?>>, c: Int, type: String, desc: Boolean) {
        assertEquals("$label: row count", original.size, sorted.size)
        // Permutation, and the original index of every sorted row (identical rows are matched in file order).
        val queues = HashMap<List<Any?>, ArrayDeque<Int>>()
        original.forEachIndexed { i, r -> queues.getOrPut(r) { ArrayDeque() }.addLast(i) }
        val origin = sorted.map { r ->
            queues[r]?.removeFirstOrNull() ?: throw AssertionError("$label: row $r is not in the file")
        }
        // Nulls last.
        val firstNull = sorted.indexOfFirst { it[c] == null }
        if (firstNull >= 0) assertTrue("$label: nulls last", sorted.drop(firstNull).all { it[c] == null })
        val keyed = sorted.indices.filter { sorted[it][c] != null }
        val typed = type == "Utf8" || type == "LargeUtf8" || type == "Boolean" || PagedTableModel.columnClassFor(type) != String::class.java
        if (!typed) return
        // NaN has no order of its own: it must sit in one block at an end of the non-null values.
        val isNaN = { i: Int -> (sorted[i][c] as? Double)?.isNaN() == true }
        val nans = keyed.filter(isNaN)
        if (nans.isNotEmpty()) {
            val real = keyed.filterNot(isNaN)
            assertTrue("$label: NaN block", nans == keyed.take(nans.size) || nans == keyed.takeLast(nans.size))
            check(label, sorted, origin, c, real, desc)
        } else {
            check(label, sorted, origin, c, keyed, desc)
        }
    }

    private fun check(label: String, sorted: List<List<Any?>>, origin: List<Int>, c: Int, positions: List<Int>, desc: Boolean) {
        for ((a, b) in positions.zipWithNext()) {
            val cmp = compareKeys(sorted[a][c]!!, sorted[b][c]!!)
            if (desc) {
                assertTrue("$label: not descending at $a: ${sorted[a][c]} vs ${sorted[b][c]}", cmp >= 0)
            } else {
                assertTrue("$label: not ascending at $a: ${sorted[a][c]} vs ${sorted[b][c]}", cmp <= 0)
            }
            if (cmp == 0) assertTrue("$label: tie at $a is not in file order", origin[a] < origin[b])
        }
    }

    private fun compareKeys(a: Any, b: Any): Int = when {
        a is Long && b is Long -> a.compareTo(b)

        a is BigInteger || b is BigInteger -> toBig(a).compareTo(toBig(b))

        a is Double && b is Double -> if (a == b) 0 else a.compareTo(b)

        // -0.0 and 0.0 tie
        a is Boolean && b is Boolean -> a.compareTo(b)

        a is String && b is String -> compareUtf8(a, b)

        else -> throw AssertionError("mixed key types ${a.javaClass} and ${b.javaClass}")
    }

    private fun toBig(x: Any): BigInteger = if (x is BigInteger) x else BigInteger.valueOf(x as Long)

    /** Rust orders strings by their UTF-8 bytes; the JVM's String order is by UTF-16 unit and differs for emoji. */
    private fun compareUtf8(a: String, b: String): Int {
        val x = a.toByteArray(Charsets.UTF_8)
        val y = b.toByteArray(Charsets.UTF_8)
        for (i in 0 until minOf(x.size, y.size)) {
            val d = (x[i].toInt() and 0xFF) - (y[i].toInt() and 0xFF)
            if (d != 0) return d
        }
        return x.size - y.size
    }
}
