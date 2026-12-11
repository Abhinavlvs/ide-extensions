package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit
import kotlin.system.measureTimeMillis

/**
 * Large-file check through the real [SidecarClient] and [PagedTableModel]. Off by default: it generates a
 * 10M-row Parquet file and needs a release sidecar. Run it with
 *
 *   ./gradlew test --tests '*LargeFileTest*' -Dbdfv.large=true
 *
 * after `cargo build --release` in `sidecar/` (the release binary and `gen_fixtures` are used when present, the
 * debug sidecar is far too slow for this). Set `-Dbdfv.large.file=<path>` to reuse an existing 10M-row file.
 * Numbers it prints are quoted in docs/large-files.md.
 */
class LargeFileTest : BasePlatformTestCase() {
    private val enabled = System.getProperty("bdfv.large") == "true"
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val toDelete = mutableListOf<Path>()

    private fun sidecarDir(): Path = Paths.get(System.getProperty("bdfv.sidecar.path")).parent.parent.parent

    private fun release(name: String): Path = sidecarDir().resolve("target/release/$name")

    private fun usedHeapMb(): Long {
        repeat(3) { System.gc() }
        val rt = Runtime.getRuntime()
        return (rt.totalMemory() - rt.freeMemory()) / (1024 * 1024)
    }

    private fun await(what: String, seconds: Long = 60, cond: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(seconds)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (cond()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(2)
        }
    }

    override fun tearDown() {
        try {
            scope.cancel()
            toDelete.forEach { Files.deleteIfExists(it) }
        } finally {
            super.tearDown()
        }
    }

    fun `test ten_million_row_parquet_end_to_end`() {
        // JUnit 3 style tests have no skip, and a no-op return would show as passed. So build.gradle.kts leaves this
        // class out of the run unless -Dbdfv.large=true is set, and running it without the flag fails loudly.
        assertTrue("LargeFileTest needs -Dbdfv.large=true", enabled)
        val bin = release("bdfv-sidecar").takeIf { Files.isExecutable(it) }
            ?: error("build the release sidecar first: cargo build --release in sidecar/")
        val file: Path = System.getProperty("bdfv.large.file")?.let { Paths.get(it) } ?: run {
            val gen = release("gen_fixtures")
            val f = Files.createTempFile("bdfv-large-", ".parquet").also { toDelete.add(it) }
            val p = ProcessBuilder(gen.toString(), "--large", f.toString(), "--rows", "10000000")
                .redirectErrorStream(true).start()
            p.inputStream.readAllBytes()
            assertEquals(0, p.waitFor())
            f
        }

        val client = runBlocking(Dispatchers.IO) { SidecarClient(bin) }
        try {
            val heapBefore = usedHeapMb()

            // open
            lateinit var info: OpenInfo
            val openMs = measureTimeMillis { info = runBlocking(Dispatchers.IO) { client.open(file.toString()) } }
            println("LARGE open: $openMs ms, loaded=${info.loaded} rows=${info.rows} capped=${info.capped}")
            assertEquals(10_000_000L, info.rows)
            assertEquals(2_000_000L, info.loaded)
            assertTrue(info.capped)
            assertTrue("open took $openMs ms", openMs < 10_000)

            // page to the end of the loaded rows, through the table model
            val model = PagedTableModel(client, info, scope)
            assertEquals(2_000_000, model.rowCount)
            val last = model.rowCount - 1
            val scrollStart = System.nanoTime()
            await("last page") { model.getValueAt(last, 0) != null }
            val scrollMs = (System.nanoTime() - scrollStart) / 1_000_000
            println("LARGE last page via model: $scrollMs ms, id=${model.getValueAt(last, 0)}")
            assertEquals(last.toLong(), model.getValueAt(last, 0))
            assertTrue("last page took $scrollMs ms", scrollMs < 1_000)

            // sort: the capped notice comes from the model
            val col = info.columns.indexOfFirst { it.name == "tag" }
            val sortStart = System.nanoTime()
            model.applySort(SortState(col, descending = true))
            await("sort notice") { model.notice.value != null }
            val sortMs = (System.nanoTime() - sortStart) / 1_000_000
            println("LARGE sort tag desc: $sortMs ms, notice='${model.notice.value}'")
            assertEquals("sorted over first 2,000,000 of 10,000,000 rows", model.notice.value)
            assertTrue("sort took $sortMs ms", sortMs < 10_000)
            await("first sorted page") { model.getValueAt(0, 0) != null }
            model.dispose()

            // load_all up to the 10M budget
            lateinit var all: LoadResult
            val loadMs = measureTimeMillis { all = runBlocking(Dispatchers.IO) { client.loadAll() } }
            println("LARGE load_all: $loadMs ms, loaded=${all.loaded} capped=${all.capped}")
            assertEquals(10_000_000L, all.loaded)
            assertFalse(all.capped)
            assertTrue("load_all took $loadMs ms", loadMs < 60_000)

            // Cancel a running sort. A sort has no cancel point in the sidecar, so it runs to the end and the
            // caller is released at once. The next request waits behind it, which proves the sort was running.
            val sortCancelMs = runBlocking(Dispatchers.IO) {
                val job = async { client.sort("tag", false) }
                delay(20)
                val t = System.nanoTime()
                withTimeout(5_000) { job.cancelAndJoin() }
                (System.nanoTime() - t) / 1_000_000
            }
            println("LARGE cancel sort: caller released after $sortCancelMs ms")
            assertTrue("cancel took $sortCancelMs ms", sortCancelMs < 1_000)
            val afterMs = measureTimeMillis { runBlocking(Dispatchers.IO) { withTimeout(30_000) { client.page(0, 10) } } }
            println("LARGE page after cancelled sort: $afterMs ms (queued behind the running sort)")
            assertTrue("the sort was not running when cancelled (next page took $afterMs ms)", afterMs > 100)

            // Cancel a running load_all: reopen (2M rows), start load_all (about 5 s uncancelled), cancel it, and
            // check the sidecar answers soon after. That is only possible if the sidecar really aborted the load.
            runBlocking(Dispatchers.IO) { client.open(file.toString()) }
            val loadCancelMs = runBlocking(Dispatchers.IO) {
                val job = async { client.loadAll() }
                delay(500)
                val t = System.nanoTime()
                withTimeout(5_000) { job.cancelAndJoin() }
                (System.nanoTime() - t) / 1_000_000
            }
            val followMs = measureTimeMillis { runBlocking(Dispatchers.IO) { withTimeout(30_000) { client.page(0, 10) } } }
            println("LARGE cancel load_all: caller released after $loadCancelMs ms, next page after $followMs ms")
            assertTrue("cancel load_all took $loadCancelMs ms", loadCancelMs < 1_000)
            assertTrue("the load_all was not aborted (next page took $followMs ms)", followMs < 2_000)

            // Cancel a running open of the same file; the sidecar must answer a new open soon after.
            val openCancelMs = runBlocking(Dispatchers.IO) {
                val job = async { client.open(file.toString()) }
                delay(300)
                val t = System.nanoTime()
                withTimeout(5_000) { job.cancelAndJoin() }
                (System.nanoTime() - t) / 1_000_000
            }
            println("LARGE cancel open: caller released after $openCancelMs ms")
            assertTrue("cancel open took $openCancelMs ms", openCancelMs < 1_000)
            val reopenMs = measureTimeMillis { runBlocking(Dispatchers.IO) { withTimeout(30_000) { client.open(file.toString()) } } }
            println("LARGE reopen after cancelled open: $reopenMs ms")
            assertTrue("open was not aborted (reopen took $reopenMs ms)", reopenMs < 5_000)

            // The sidecar holds the rows, not the JVM.
            val heapGrowth = usedHeapMb() - heapBefore
            println("LARGE JVM heap growth over the whole run: $heapGrowth MB")
            assertTrue("heap grew by $heapGrowth MB", heapGrowth < 256)
        } finally {
            client.dispose()
        }
    }
}
