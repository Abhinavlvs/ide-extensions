package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.withTimeout
import java.nio.file.Paths
import java.util.Random
import java.util.concurrent.TimeUnit

/**
 * Process lifecycle against the real sidecar: killing it at random points and opening and closing clients in a loop.
 * Nothing here sleeps to "let things settle": every wait polls a condition with a deadline.
 */
class SidecarLifecycleTest : BasePlatformTestCase() {
    private val clients = mutableListOf<SidecarClient>()

    private fun binary() = Paths.get(System.getProperty("bdfv.sidecar.path"))

    private fun fixture(name: String): String = Paths.get("..", "fixtures", name).toAbsolutePath().normalize().toString()

    private fun newClient(): SidecarClient = runBlocking(Dispatchers.IO) { SidecarClient(binary()) }.also { clients += it }

    override fun tearDown() {
        try {
            clients.forEach { it.dispose() }
        } finally {
            super.tearDown()
        }
    }

    private fun sidecarChildren(): List<ProcessHandle> =
        ProcessHandle.current().children().filter { h -> h.info().command().map { it.endsWith("bdfv-sidecar") }.orElse(false) }.toList()

    private fun sidecarThreads(): List<String> =
        Thread.getAllStackTraces().keys.filter { it.isAlive && it.name.startsWith("bdfv-sidecar") }.map { it.name }

    private fun pollUntil(what: String, seconds: Long = 15, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(seconds)
        while (!condition()) {
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(10)
        }
    }

    fun `test killing_the_sidecar_at_random_points_fails_requests_with_io_and_never_hangs`() {
        val random = Random(1211)
        val outcomes = mutableMapOf("ok" to 0, "io" to 0)
        repeat(40) { round ->
            val c = newClient()
            val killAfterMs = random.nextInt(40).toLong()
            // withTimeout turns a hang into a test failure naming the round.
            runBlocking(Dispatchers.IO) {
                withTimeout(30_000) {
                    supervisorScope {
                        val work = (0 until 12).map { i ->
                            async {
                                try {
                                    when (i % 4) {
                                        0 -> c.open(fixture("types.parquet"))
                                        1 -> c.page(0, 500)
                                        2 -> c.sort("i32", i % 8 < 4)
                                        else -> c.loadAll()
                                    }
                                    "ok"
                                } catch (e: ViewerException) {
                                    "${e.kind.wire}: ${e.message}"
                                }
                            }
                        }
                        val killer = async {
                            delay(killAfterMs)
                            c.process.destroyForcibly()
                        }
                        val results = work.awaitAll()
                        killer.await()
                        for (r in results) {
                            // Allowed: success, the transport failing because of the kill, and the one documented answer
                            // of the sidecar to page, sort or load_all that overtook the open ("no file is open", kind io).
                            val kind = r.substringBefore(':')
                            val killed = r.contains("sidecar exited unexpectedly") || r.contains("sidecar reader failed")
                            val overtook = r == "io: no file is open"
                            assertTrue(
                                "round $round: unexpected outcome '$r'",
                                r == "ok" || (kind == ErrorKind.IO.wire && (killed || overtook)),
                            )
                            val key = if (r == "ok") "ok" else "io"
                            outcomes[key] = (outcomes[key] ?: 0) + 1
                        }
                    }
                }
            }
            // After the kill every call fails fast with io, and the process is gone.
            pollUntil("round $round: process exit") { !c.process.isAlive }
            val e = try {
                runBlocking(Dispatchers.IO) { withTimeout(10_000) { c.page(0, 10) } }
                null
            } catch (e: ViewerException) {
                e
            }
            assertNotNull("round $round: a call after the kill must fail", e)
            assertEquals("round $round: ${e!!.message}", ErrorKind.IO, e.kind)
            assertEquals("round $round: no request may stay pending", 0, c.pendingCount)
        }
        assertTrue("some requests were failed by the kill: $outcomes", (outcomes["io"] ?: 0) > 0)
    }

    fun `test killing_after_every_command_of_a_session_reports_io`() {
        for (step in 0..3) {
            val c = newClient()
            runBlocking(Dispatchers.IO) {
                withTimeout(30_000) {
                    c.open(fixture("flat.parquet"))
                    if (step >= 1) c.page(0, 5)
                    if (step >= 2) c.sort("id", true)
                    if (step >= 3) c.loadAll()
                }
            }
            c.process.destroyForcibly()
            pollUntil("step $step: process exit") { !c.process.isAlive }
            for (call in listOf<suspend () -> Any?>({
                c.page(0, 5)
            }, { c.sort("id", false) }, { c.loadAll() }, { c.open(fixture("flat.parquet")) })) {
                val e = try {
                    runBlocking(Dispatchers.IO) { withTimeout(10_000) { call() } }
                    fail("step $step: call after the kill must fail")
                    return
                } catch (e: ViewerException) {
                    e
                }
                assertEquals("step $step: ${e.message}", ErrorKind.IO, e.kind)
            }
        }
    }

    fun `test opening_and_closing_100_clients_leaks_no_process_and_no_thread`() {
        val threadsBefore = sidecarThreads().size
        val processesBefore = sidecarChildren().size
        repeat(100) { n ->
            val c = newClient()
            // Alternate: close right after start, after open, and after a page.
            runBlocking(Dispatchers.IO) {
                withTimeout(30_000) {
                    if (n % 3 >= 1) c.open(fixture("flat.parquet"))
                    if (n % 3 >= 2) c.page(0, 5)
                }
            }
            c.dispose()
            clients.remove(c)
        }
        pollUntil("every sidecar process gone") { sidecarChildren().size <= processesBefore }
        pollUntil("every sidecar thread gone") { sidecarThreads().size <= threadsBefore }
        // Deltas against the baseline taken at the start: leftovers of earlier tests may still be exiting, never more.
        assertTrue("processes: ${sidecarChildren().size} > $processesBefore", sidecarChildren().size <= processesBefore)
        assertTrue("threads: ${sidecarThreads()} (before: $threadsBefore)", sidecarThreads().size <= threadsBefore)
    }

    fun `test 100_clients_alive_at_once_are_all_released_by_dispose`() {
        val processesBefore = sidecarChildren().size
        val many = (0 until 100).map { newClient() }
        pollUntil("100 processes running") { sidecarChildren().size >= processesBefore + 100 }
        many.forEach { it.dispose() }
        pollUntil("all gone") { sidecarChildren().size <= processesBefore }
        assertTrue(many.none { it.process.isAlive })
    }

    fun `test dispose_while_requests_are_pending_fails_them_with_io`() {
        val c = newClient()
        val results = runBlocking(Dispatchers.IO) {
            withTimeout(30_000) {
                supervisorScope {
                    val calls = (0 until 20).map {
                        async {
                            runCatching {
                                c.open(fixture("types.avro"))
                                c.page(0, 100)
                            }
                        }
                    }
                    c.dispose()
                    calls.awaitAll()
                }
            }
        }
        for (r in results) {
            val e = r.exceptionOrNull()
            if (e != null) assertEquals(e.message, ErrorKind.IO, (e as ViewerException).kind)
        }
        pollUntil("process exit") { !c.process.isAlive }
    }

    fun `test a_missing_binary_is_reported_as_io_not_an_unchecked_exception`() {
        val e = try {
            runBlocking(Dispatchers.IO) { SidecarClient(Paths.get("no", "such", "bdfv-sidecar")) }
            fail("expected ViewerException")
            return
        } catch (e: ViewerException) {
            e
        }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(e.message, e.message!!.contains("Could not start the sidecar"))
    }
}
