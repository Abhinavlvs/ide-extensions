package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.withTimeout
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit

class SidecarClientTest : BasePlatformTestCase() {
    private val clients = mutableListOf<SidecarClient>()
    private val temps = mutableListOf<Path>()

    private fun binary(): Path = Paths.get(System.getProperty("bdfv.sidecar.path"))

    private fun fixture(name: String): String = Paths.get("..", "fixtures", name).toAbsolutePath().normalize().toString()

    private fun newClient(bin: Path = binary()): SidecarClient = // Constructed off the EDT, as the client requires.
        runBlocking(Dispatchers.IO) { SidecarClient(bin) }.also { clients += it }

    // Tests run on the EDT; the client forbids being called from it, so run on IO. Every call has a timeout so a
    // regression fails the test instead of hanging the suite.
    private fun <T> io(timeoutMs: Long = 30_000, block: suspend CoroutineScope.() -> T): T =
        runBlocking(Dispatchers.IO) { withTimeout(timeoutMs) { block() } }

    private fun thrown(block: () -> Unit): ViewerException {
        try {
            block()
        } catch (e: ViewerException) {
            return e
        }
        fail("expected ViewerException")
        throw IllegalStateException()
    }

    override fun tearDown() {
        try {
            clients.forEach { it.dispose() }
            temps.forEach { Files.deleteIfExists(it) }
        } finally {
            super.tearDown()
        }
    }

    // ---- fake sidecar -----------------------------------------------------------------------------------------

    private fun frame(kind: Char, payload: ByteArray): ByteArray =
        ByteBuffer.allocate(5 + payload.size).putInt(payload.size).put(kind.code.toByte()).put(payload).array()

    private fun json(s: String) = frame('J', s.toByteArray())

    private fun temp(prefix: String, suffix: String): Path = Files.createTempFile(prefix, suffix).also { temps.add(it) }

    private class Fake(val script: Path, val log: Path)

    /**
     * A shell script standing in for the sidecar. It first writes [preamble] to stdout, then logs every command line
     * to [Fake.log] and answers `{"id":N,"ok":true}` for each, except `page` and `filter` commands, which are never answered.
     * With [exitAfterPreamble] it exits right after the preamble.
     */
    private fun fake(preamble: ByteArray = ByteArray(0), exitAfterPreamble: Boolean = false, holdOpensUntil: Path? = null): Fake {
        val pre = temp("fake-pre", ".bin").also { Files.write(it, preamble) }
        val log = temp("fake-log", ".txt")
        val script = temp("fake-sidecar", ".sh")
        val body = if (holdOpensUntil != null) {
            holdingBody(log, holdOpensUntil)
        } else if (exitAfterPreamble) {
            "exit 0"
        } else {
            """
            while IFS= read -r line; do
              echo "${'$'}line" >> '$log'
              case "${'$'}line" in *'"cmd":"page"'*|*'"cmd":"filter"'*) continue;; esac
              id=${'$'}(echo "${'$'}line" | sed -n 's/^{"id":\([0-9]*\).*/\1/p')
              body="{\"id\":${'$'}id,\"ok\":true}"
              len=${'$'}{#body}
              printf "\\000\\000\\000\\${'$'}(printf %03o ${'$'}len)J%s" "${'$'}body"
            done
            """.trimIndent()
        }
        Files.writeString(script, "#!/bin/sh\ncat '$pre'\n$body\n")
        script.toFile().setExecutable(true)
        return Fake(script, log)
    }

    /**
     * Loop of a fake whose `open` commands get no answer until the file [release] exists, like a sidecar whose worker is
     * busy: the open is parked, later lines are still read, a `cancel` for a parked open answers it with a `cancelled`
     * error, and once [release] exists the next line read (any command) flushes the parked opens that were not cancelled.
     */
    private fun holdingBody(log: Path, release: Path): String = """
        reply() { len=§{#1}; printf "\\000\\000\\000\\§(printf %03o §len)J%s" "§1"; }
        : > '$log.parked'; : > '$log.cancelled'
        while IFS= read -r line; do
          echo "§line" >> '$log'
          if [ -e '$release' ]; then
            while IFS= read -r p; do
              grep -qx "§p" '$log.cancelled' || reply "{\"id\":§p,\"ok\":true,\"format\":\"parquet\",\"columns\":[],\"rows\":0,\"loaded\":0,\"matched\":0,\"capped\":false}"
            done < '$log.parked'
            : > '$log.parked'
          fi
          id=§(echo "§line" | sed -n 's/^{"id":\([0-9]*\).*/\1/p')
          case "§line" in
            *'"cmd":"open"'*) if [ -e '$release' ]; then reply "{\"id\":§id,\"ok\":true,\"format\":\"parquet\",\"columns\":[],\"rows\":0,\"loaded\":0,\"matched\":0,\"capped\":false}"; else echo "§id" >> '$log.parked'; fi;;
            *'"cmd":"cancel"'*)
              t=§(echo "§line" | sed -n 's/.*"target":\([0-9]*\).*/\1/p')
              if grep -qx "§t" '$log.parked'; then
                echo "§t" >> '$log.cancelled'
                reply "{\"id\":§t,\"ok\":false,\"error\":{\"kind\":\"cancelled\",\"message\":\"cancelled\"}}"
              fi
              reply "{\"id\":§id,\"ok\":true}";;
            *'"cmd":"page"'*) ;;
            *) reply "{\"id\":§id,\"ok\":true}";;
          esac
        done
    """.trimIndent().replace('§', '$')

    private fun waitForLog(f: Fake, needle: String) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (System.nanoTime() < deadline) {
            if (Files.readString(f.log).contains(needle)) return
            Thread.sleep(25)
        }
        fail("fake sidecar never received: $needle; log=${Files.readString(f.log)}")
    }

    private fun assertDeadWithIo(c: SidecarClient) {
        val e = thrown { io(10_000) { c.sort(null, false) } }
        assertEquals(ErrorKind.IO, e.kind)
        val e2 = thrown { io(10_000) { c.page(0, 1) } }
        assertEquals(ErrorKind.IO, e2.kind)
    }

    // ---- real sidecar -----------------------------------------------------------------------------------------

    fun `test open_and_page_flat_fixture`() {
        val c = newClient()
        val info = io { c.open(fixture("flat.parquet")) }
        assertEquals("parquet", info.format)
        assertEquals(listOf("id", "big", "score", "active", "name"), info.columns.map { it.name })
        assertEquals(listOf("Int32", "Int64", "Float64", "Boolean", "Utf8"), info.columns.map { it.type })
        assertEquals(5L, info.rows)
        assertEquals(5L, info.loaded)
        assertFalse(info.capped)
        val page = io { c.page(0, 2) }
        assertEquals(listOf("id", "big", "score", "active", "name"), page.columns)
        assertEquals(listOf<Any?>(1L, 10000000000L, 1.5, true, "alpha"), page.rows[0])
        assertEquals(listOf<Any?>(2L, 20L, -2.25, false, "beta"), page.rows[1])
        assertEquals(2, page.rows.size)
        assertEquals(0, c.pendingCount)
    }

    fun `test corrupt_fixture_throws_viewer_exception_corrupt`() {
        val c = newClient()
        val e = thrown { io { c.open(fixture("corrupt.parquet")) } }
        assertEquals(ErrorKind.CORRUPT, e.kind)
    }

    fun `test dispose_kills_process`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        val p = c.process
        assertTrue(p.isAlive)
        c.dispose()
        assertTrue(p.waitFor(5, TimeUnit.SECONDS))
        assertFalse(p.isAlive)
    }

    fun `test dispose_is_idempotent`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        c.dispose()
        c.dispose()
        assertTrue(c.process.waitFor(5, TimeUnit.SECONDS))
        assertEquals(ErrorKind.IO, thrown { io { c.page(0, 1) } }.kind)
    }

    fun `test file_deleted_after_open_gives_io_error`() {
        val tmp = Files.createTempFile("gone", ".parquet")
        Files.copy(Paths.get(fixture("flat.parquet")), tmp, java.nio.file.StandardCopyOption.REPLACE_EXISTING)
        val c = newClient()
        try {
            io { c.open(tmp.toString()) }
            Files.delete(tmp)
            // Pages are served from memory; re-opening the deleted path must fail with io.
            assertEquals(ErrorKind.IO, thrown { io { c.open(tmp.toString()) } }.kind)
        } finally {
            Files.deleteIfExists(tmp)
        }
    }

    fun `test error_frame_for_unknown_column_maps_to_exception`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        val e = thrown { io { c.sort("no_such_column", false) } }
        assertEquals(ErrorKind.IO, e.kind) // the sidecar reports "io error: unknown column: ..."
        assertTrue(e.message!!.contains("unknown column"))
        // The client stays usable after a request-level error.
        assertEquals(5, io { c.page(0, 10) }.rows.size)
        assertEquals(0, c.pendingCount)
    }

    fun `test back_to_back_open_sort_page_in_order`() {
        val c = newClient()
        val page = io {
            coroutineScope {
                // UNDISPATCHED: each request is enqueued before the next async starts, so the order is fixed.
                val o = async(start = CoroutineStart.UNDISPATCHED) { c.open(fixture("flat.parquet")) }
                val s = async(start = CoroutineStart.UNDISPATCHED) { c.sort("id", true) }
                val p = async(start = CoroutineStart.UNDISPATCHED) { c.page(0, 5) }
                o.await()
                s.await()
                p.await()
            }
        }
        assertEquals(listOf(5L, 4L, 3L, 2L, 1L), page.rows.map { it[0] })
    }

    fun `test second_client_is_independent`() {
        val a = newClient()
        val b = newClient()
        io { a.open(fixture("flat.parquet")) }
        io { b.open(fixture("nullable.parquet")) }
        assertNotSame(a.process, b.process)
        b.dispose()
        assertTrue(a.process.isAlive)
        assertEquals(1, io { a.page(0, 1) }.rows.size)
    }

    fun `test cancel_queued_open_reports_cancelled`() {
        // Deterministic: the fake keeps every open unanswered until the release file exists, so the second open is queued
        // behind the first however fast the machine is. (The real sidecar's cancel of a queued open is covered by the
        // Rust protocol tests.)
        val release = temp("fake-release", ".flag").also { Files.delete(it) }
        val f = fake(holdOpensUntil = release)
        // The fake writes <log>.parked and <log>.cancelled next to its log; remove them and the release flag with the test.
        temps += listOf(Path.of("${f.log}.parked"), Path.of("${f.log}.cancelled"), release)
        val c = newClient(f.script)
        io(30_000) {
            supervisorScope {
                val first = async(start = CoroutineStart.UNDISPATCHED) { c.open("first") }
                val second = async(start = CoroutineStart.UNDISPATCHED) { c.open("second") }
                assertEquals(2, c.lastRequestId)
                c.cancel(2)
                val e = try {
                    second.await()
                    null
                } catch (e: ViewerException) {
                    e
                }
                assertNotNull("the queued open must not complete", e)
                assertEquals(ErrorKind.CANCELLED, e!!.kind)
                assertTrue("the first open is still waiting", first.isActive)
                Files.createFile(release) // the busy worker is free again
                c.sort(null, false) // any command makes the fake flush the parked, uncancelled open
                assertEquals("parquet", first.await().format) // the first, uncancelled open still completes
            }
        }
        // The client is still usable.
        assertEquals("parquet", io { c.open("third") }.format)
    }

    // ---- fake sidecar -----------------------------------------------------------------------------------------

    fun `test sidecar_killed_mid_request_throws_io_not_hang`() {
        val c = newClient(fake().script)
        val t = Thread {
            Thread.sleep(500)
            c.process.destroyForcibly()
        }
        t.start()
        val start = System.nanoTime()
        val e = thrown { io(20_000) { c.page(0, 10) } }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(TimeUnit.NANOSECONDS.toSeconds(System.nanoTime() - start) < 10)
        assertEquals(0, c.pendingCount)
        assertDeadWithIo(c) // unusable afterwards, and fails fast
    }

    fun `test coroutine_cancel_sends_cancel_and_client_still_works`() {
        val f = fake()
        val c = newClient(f.script)
        io {
            val job = launch(start = CoroutineStart.UNDISPATCHED) { c.page(0, 5) }
            assertEquals(1, c.lastRequestId)
            waitForLogAsync(f, """"cmd":"page"""")
            job.cancelAndJoin()
            assertTrue(job.isCancelled)
        }
        waitForLog(f, """"cmd":"cancel","target":1""")
        assertEquals(0, c.pendingCount)
        io { c.sort(null, false) } // answered by the fake: the client is alive
        assertTrue(c.process.isAlive)
    }

    fun `test coroutine_cancel_of_filter_sends_cancel_and_client_still_works`() {
        val f = fake()
        val c = newClient(f.script)
        io {
            val job = launch(start = CoroutineStart.UNDISPATCHED) { c.filter(listOf(ColumnFilter("id", FilterOp.GE, "2"))) }
            assertEquals(1, c.lastRequestId)
            assertEquals(1, c.lastLongRequestId)
            waitForLogAsync(f, """"cmd":"filter"""")
            job.cancelAndJoin()
            assertTrue(job.isCancelled)
        }
        waitForLog(f, """"cmd":"cancel","target":1""")
        assertEquals(0, c.pendingCount)
        io { c.sort(null, false) }
        assertTrue(c.process.isAlive)
    }

    fun `test filter_then_page_returns_matching_rows_and_clear_restores_all`() {
        val c = newClient()
        val open = io { c.open(fixture("flat.parquet")) }
        assertEquals(open.loaded, open.matched)
        val r = io { c.filter(listOf(ColumnFilter("id", FilterOp.BETWEEN, "2", "4"))) }
        assertEquals(FilterResult(3, 5), r)
        assertEquals(listOf(2L, 3L, 4L), io { c.page(0, 10) }.rows.map { it[0] })
        val text = io { c.filter(listOf(ColumnFilter("name", FilterOp.CONTAINS, "ALPHA", ignoreCase = true))) }
        assertEquals(1L, text.matched)
        val all = io { c.loadAll() }
        assertEquals(LoadResult(5, false, 1), all)
        assertEquals(FilterResult(5, 5), io { c.filter(emptyList()) })
        assertEquals(5, io { c.page(0, 10) }.rows.size)
        assertEquals(0, c.pendingCount)
    }

    fun `test filter_error_maps_to_io_and_keeps_the_previous_filter`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        io { c.filter(listOf(ColumnFilter("id", FilterOp.GE, "4"))) }
        val missing = thrown { io { c.filter(listOf(ColumnFilter("no_such_column", FilterOp.EQUALS, "1"))) } }
        assertEquals(ErrorKind.IO, missing.kind)
        val noValue = thrown { io { c.filter(listOf(ColumnFilter("id", FilterOp.EQUALS))) } }
        assertEquals(ErrorKind.IO, noValue.kind)
        assertEquals(listOf(4L, 5L), io { c.page(0, 10) }.rows.map { it[0] })
    }

    fun `test every_filter_op_wire_name_is_accepted_by_the_sidecar`() {
        val c = newClient()
        io { c.open(fixture("types.parquet")) }
        for (op in FilterOp.entries) {
            // A real sidecar answers an unknown operator with "unknown op"; any other outcome means the name parsed.
            val e = try {
                io { c.filter(listOf(ColumnFilter("no_such_column", op, "1", "2"))) }
                null
            } catch (e: ViewerException) {
                e
            }
            assertFalse("${op.wire}: ${e?.message}", e?.message?.contains("unknown op") == true)
        }
        assertEquals(15, FilterOp.entries.size)
    }

    private suspend fun waitForLogAsync(f: Fake, needle: String) = kotlinx.coroutines.withContext(Dispatchers.IO) {
        waitForLog(f, needle)
    }

    fun `test late_page_reply_for_cancelled_request_is_dropped`() {
        // Unsolicited ok J frame for id 99 plus its A frame, as if a cancelled page had already been answered.
        val pre = ByteArrayOutputStream().apply {
            write(json("""{"id":99,"ok":true,"offset":0,"rows":0}"""))
            write(frame('A', "not-looked-at".toByteArray()))
        }.toByteArray()
        val c = newClient(fake(pre).script)
        io { c.sort(null, false) } // answered after the unsolicited frames, so they were processed first
        assertTrue(c.process.isAlive)
        assertEquals(0, c.pendingCount)
        io { c.sort("x", true) }
    }

    fun `test malformed_frame_kind_is_io_and_fatal`() {
        val c = newClient(fake(frame('X', "{}".toByteArray())).script)
        assertDeadWithIo(c)
    }

    fun `test oversized_frame_length_is_io_and_fatal`() {
        val head = ByteBuffer.allocate(5).putInt(Int.MAX_VALUE).put('J'.code.toByte()).array()
        val c = newClient(fake(head).script)
        assertDeadWithIo(c)
    }

    fun `test unexpected_arrow_frame_is_io_and_fatal`() {
        val c = newClient(fake(frame('A', "abcd".toByteArray())).script)
        assertDeadWithIo(c)
    }

    fun `test page_ok_frame_missing_arrow_is_io_and_fatal`() {
        val pre = ByteArrayOutputStream().apply {
            write(json("""{"id":1,"ok":true,"offset":0,"rows":0}"""))
            write(json("""{"id":2,"ok":true}"""))
        }.toByteArray()
        val c = newClient(fake(pre).script)
        assertDeadWithIo(c)
    }

    fun `test frame_length_at_cap_then_eof_fails_pending_fast`() {
        val head = ByteBuffer.allocate(5).putInt(256 * 1024 * 1024).put('J'.code.toByte()).array()
        val c = newClient(fake(head, exitAfterPreamble = true).script)
        val start = System.nanoTime()
        assertEquals(ErrorKind.IO, thrown { io(20_000) { c.page(0, 1) } }.kind)
        assertTrue(TimeUnit.NANOSECONDS.toSeconds(System.nanoTime() - start) < 10)
        assertEquals(0, c.pendingCount)
    }

    fun `test malformed_json_in_frame_is_io_and_fatal`() {
        val c = newClient(fake(json("this is not json")).script)
        assertDeadWithIo(c)
    }

    fun `test reader_failure_keeps_the_cause_for_the_log`() {
        // A JSON shape bug in the reader loop (non numeric id) is not a ViewerException: the cause must survive.
        val c = newClient(fake(json("""{"id":"x","ok":true}""")).script)
        val e = thrown { io(10_000) { c.sort(null, false) } }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(e.message, e.message!!.startsWith("sidecar reader failed"))
        assertTrue("cause is kept: ${e.cause}", e.cause is NumberFormatException)
    }

    fun `test oversized_page_frame_fails_only_that_request_and_the_client_survives`() {
        val pre1 = ByteArrayOutputStream().apply {
            write(json("""{"id":1,"ok":true,"offset":0,"rows":1}"""))
            write(ByteBuffer.allocate(5).putInt(5000).put('A'.code.toByte()).array())
            write(ByteArray(5000) { 7 })
        }.toByteArray()
        val pre2 = json("""{"id":2,"ok":true}""")
        val p1 = temp("big-pre1", ".bin").also { Files.write(it, pre1) }
        val p2 = temp("big-pre2", ".bin").also { Files.write(it, pre2) }
        val script = temp("fake-big", ".sh")
        // Replies only after it has read the command, so the request is registered when the reply arrives.
        Files.writeString(script, "#!/bin/sh\nread -r l1\ncat '$p1'\nread -r l2\ncat '$p2'\nsleep 30\n")
        script.toFile().setExecutable(true)
        val c = runBlocking(Dispatchers.IO) { SidecarClient(script, maxFrameBytes = 1024) }.also { clients += it }
        val e = thrown { io(10_000) { c.page(0, 1) } }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(e.message, e.message!!.contains("too large"))
        io(10_000) { c.sort(null, false) } // the same client still answers
        assertEquals(0, c.pendingCount)
    }

    fun `test stderr_drain_caps_lines_and_line_length_and_escapes_controls`() {
        val lines = mutableListOf<String>()
        var dropped = 0
        val text =
            "bdfv-sidecar: panic at x\r\n" + "y".repeat(10_000) + "\n" + "ctl\u0007\n" + (1..500).joinToString("") { "l$it\n" } +
                "tail-no-newline"
        SidecarClient.drainStderr(text.byteInputStream(), { lines += it }, { dropped = it }, maxLines = 10, maxLineChars = 50)
        assertEquals(10, lines.size)
        assertEquals("bdfv-sidecar: panic at x", lines[0])
        assertEquals("y".repeat(50) + "…", lines[1])
        assertEquals("ctl{U+0007}", lines[2])
        assertEquals("l1", lines[3])
        assertEquals(504 - 10, dropped)
    }

    fun `test stderr_drain_reports_nothing_dropped_for_short_output`() {
        val lines = mutableListOf<String>()
        var dropped = -1
        SidecarClient.drainStderr("a\nb\n".byteInputStream(), { lines += it }, { dropped = it })
        assertEquals(listOf("a", "b"), lines)
        assertEquals(-1, dropped)
    }

    // ---- export -----------------------------------------------------------------------------------------------

    // Deleted in tearDown once empty; the tests delete their files.
    private fun tempDir(): Path = Files.createTempDirectory("bdfv-export").also { temps.add(it) }

    private fun exportTemps(dir: Path): List<String> =
        Files.list(dir).use { s -> s.map { it.fileName.toString() }.filter { it.startsWith(".bdfv-export-") }.toList() }

    private fun clean(dir: Path) {
        dir.toFile().listFiles()?.forEach { it.delete() }
    }

    fun `test export_writes_every_format_with_progress_and_the_reply_counts`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        val dir = tempDir()
        try {
            for (f in ExportFormat.entries) {
                val target = dir.resolve("out.${f.wire}")
                val progress = mutableListOf<Long>()
                var started = -1
                val r = io { c.export(f, ExportOptions(), target.toString(), false, { progress += it }, { started = it }) }
                assertEquals(ExportResult(5, Files.size(target)), r)
                // The first window is one row; later frames are rate-limited (at most 10 a second), so they may be skipped.
                assertTrue("progress for ${f.wire}: $progress", progress.isNotEmpty() && progress.all { it in 1L..5L })
                assertEquals("progress for ${f.wire} increases", progress.sorted().distinct(), progress)
                assertEquals(c.lastLongRequestId, started)
            }
            assertTrue(Files.readString(dir.resolve("out.sql_single")).contains("INSERT INTO \"flat\""))
            assertTrue(Files.readString(dir.resolve("out.csv")).startsWith("id,big,score,active,name\n1,"))
            assertEquals(emptyList<String>(), exportTemps(dir))
            assertEquals(0, c.pendingCount)
        } finally {
            clean(dir)
        }
    }

    fun `test export_refusals_and_bad_options_map_to_io_and_the_client_stays_usable`() {
        val c = newClient()
        val noFile = thrown { io { c.export(ExportFormat.CSV, ExportOptions(), "/nope.csv", false) } }
        assertEquals(ErrorKind.IO, noFile.kind)
        io { c.open(fixture("flat.parquet")) }
        val dir = tempDir()
        try {
            val target = dir.resolve("out.csv")
            Files.writeString(target, "old")
            val exists = thrown { io { c.export(ExportFormat.CSV, ExportOptions(), target.toString(), false) } }
            assertEquals(ErrorKind.IO, exists.kind)
            assertTrue(exists.message, exists.message!!.contains("file already exists"))
            assertEquals("old", Files.readString(target))
            val source = thrown { io { c.export(ExportFormat.CSV, ExportOptions(), fixture("flat.parquet"), true) } }
            assertEquals(ErrorKind.IO, source.kind)
            val transpose = thrown { io { c.export(ExportFormat.JSON, ExportOptions(transpose = true), target.toString(), true) } }
            assertEquals(ErrorKind.IO, transpose.kind)
            assertEquals("old", Files.readString(target))
            assertEquals(5L, io { c.export(ExportFormat.CSV, ExportOptions(), target.toString(), true) }.rows)
            assertEquals(emptyList<String>(), exportTemps(dir))
            assertEquals(0, c.pendingCount)
        } finally {
            clean(dir)
        }
    }

    fun `test cancel_from_progress_stops_the_export_and_leaves_no_file`() {
        val dir = tempDir()
        val big = dir.resolve("big.parquet")
        try {
            val gen = ProcessBuilder(binary().resolveSibling("gen_fixtures").toString(), "--large", big.toString(), "--rows", "300000")
                .inheritIO()
                .start()
            assertTrue(gen.waitFor(120, TimeUnit.SECONDS))
            assertEquals(0, gen.exitValue())
            val c = newClient()
            io(60_000) { c.open(big.toString()) }
            val target = dir.resolve("out.csv")
            val id = java.util.concurrent.atomic.AtomicInteger(-1)
            val e = thrown {
                io(60_000) {
                    c.export(ExportFormat.CSV, ExportOptions(), target.toString(), false, { c.cancel(id.get()) }, { id.set(it) })
                }
            }
            assertEquals(ErrorKind.CANCELLED, e.kind)
            assertFalse(Files.exists(target))
            assertEquals(emptyList<String>(), exportTemps(dir))
            assertEquals(0, c.pendingCount)
            assertEquals(2, io { c.exportText(ExportFormat.CSV, ExportOptions(header = false), 2, null) }.text.lines().size - 1)
        } finally {
            clean(dir)
        }
    }

    fun `test export_text_caps_and_reports_truncated_without_changing_the_long_request_id`() {
        val c = newClient()
        io { c.open(fixture("flat.parquet")) }
        val longId = c.lastLongRequestId
        var started = -1
        val all = io { c.exportText(ExportFormat.CSV, ExportOptions(), null, null, { started = it }) }
        assertEquals(ExportText(all.text, false), all)
        assertEquals(6, all.text.lines().size - 1)
        assertEquals(c.lastRequestId, started)
        assertEquals(longId, c.lastLongRequestId)
        val two = io { c.exportText(ExportFormat.CSV, ExportOptions(), 2, null) }
        assertTrue(two.truncated)
        assertEquals(all.text.lines().take(3).joinToString("\n") + "\n", two.text)
        val cut = io { c.exportText(ExportFormat.JSON, ExportOptions(), null, 4) }
        assertEquals(ExportText("[\n{\"", true), cut)
        val bad = thrown { io { c.exportText(ExportFormat.SQL_MULTI, ExportOptions(rowsPerStatement = 0), null, null) } }
        assertEquals(ErrorKind.IO, bad.kind)
    }

    fun `test progress_frames_for_an_export_do_not_break_the_page_pairing`() {
        // The fake reads the export (id 1) and the page (id 2), then answers: a progress frame for 1, the page J and A frames
        // for 2, another progress frame for 1, then the export reply.
        val arrow = javaClass.classLoader.getResourceAsStream("flat-page.arrow")!!.use { it.readBytes() }
        val pre = ByteArrayOutputStream().apply {
            write(json("""{"id":1,"progress":3}"""))
            write(json("""{"id":2,"ok":true,"offset":0,"rows":5}"""))
            write(frame('A', arrow))
            write(json("""{"id":1,"progress":7}"""))
            write(json("""{"id":1,"ok":true,"rows_written":7,"bytes":70}"""))
        }.toByteArray()
        val p = temp("progress-pre", ".bin").also { Files.write(it, pre) }
        val script = temp("fake-progress", ".sh")
        Files.writeString(script, "#!/bin/sh\nread -r l1\nread -r l2\ncat '$p'\nsleep 30\n")
        script.toFile().setExecutable(true)
        val c = newClient(script)
        val progress = java.util.concurrent.CopyOnWriteArrayList<Long>()
        val (result, page) = io {
            coroutineScope {
                val e = async(start = CoroutineStart.UNDISPATCHED) {
                    c.export(ExportFormat.CSV, ExportOptions(), "/x.csv", false, { progress += it })
                }
                val pg = async(start = CoroutineStart.UNDISPATCHED) { c.page(0, 5) }
                e.await() to pg.await()
            }
        }
        assertEquals(ExportResult(7, 70), result)
        assertEquals(listOf(3L, 7L), progress.toList())
        assertEquals(5, page.rows.size)
        assertEquals(listOf("id", "big", "score", "active", "name"), page.columns)
        assertTrue(c.process.isAlive)
        assertEquals(0, c.pendingCount)
    }

    // ---- locator ----------------------------------------------------------------------------------------------

    fun `test locator_install_extracts_reuses_and_replaces`() {
        val dir = Files.createTempDirectory("bdfv-loc")
        try {
            val a = "binary-a".toByteArray()
            val p = SidecarLocator.install(a, dir, "bdfv-sidecar")
            assertTrue(Files.isExecutable(p))
            assertEquals(String(a), Files.readString(p))
            val inode = Files.readAttributes(p, "unix:ino")["ino"]
            // Identical content: reused, not rewritten.
            assertEquals(p, SidecarLocator.install(a, dir, "bdfv-sidecar"))
            assertEquals(inode, Files.readAttributes(p, "unix:ino")["ino"])
            // Different content: replaced, still executable, no temp files left behind.
            val b = "binary-b-longer".toByteArray()
            SidecarLocator.install(b, dir, "bdfv-sidecar")
            assertEquals(String(b), Files.readString(p))
            assertTrue(Files.isExecutable(p))
            Files.list(dir).use { assertEquals(listOf("bdfv-sidecar"), it.map { f -> f.fileName.toString() }.toList()) }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }

    fun `test locator_override_property_is_used`() {
        assertEquals(binary(), SidecarLocator.binaryPath())
    }
}
