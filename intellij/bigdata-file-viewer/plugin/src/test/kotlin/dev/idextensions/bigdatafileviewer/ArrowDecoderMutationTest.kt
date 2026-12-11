package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase
import java.io.DataInputStream
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.Random
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/**
 * Mutation test for [ArrowFrameDecoder]: real page payloads (the committed `flat-page.arrow` and one page of every
 * readable fixture, captured from the real sidecar) are truncated at every length, bit-flipped, overwritten and
 * extended with garbage. Every case runs on a worker with a 20 s limit and must end in a [DecodedPage] or one of the
 * two documented exceptions: [ArrowDecodeException] (malformed input) or [IllegalArgumentException] (well-formed
 * Arrow of a type the grid does not show). Anything else, including an Error such as OutOfMemoryError or
 * StackOverflowError, or a hang, fails the test.
 *
 * Seeded (reproducible). `BDFV_FUZZ_ITERS` sets the random mutations per page (default 300; the scheduled CI job uses more).
 */
class ArrowDecoderMutationTest : TestCase() {
    private val pool = Executors.newCachedThreadPool { r -> Thread(r, "bdfv-mutation").apply { isDaemon = true } }
    private val decoder = ArrowFrameDecoder()

    private class Tally {
        var ok = 0
        var malformed = 0
        var unsupported = 0
    }

    override fun tearDown() {
        try {
            pool.shutdownNow()
        } finally {
            super.tearDown()
        }
    }

    private fun iterations(): Int = System.getenv("BDFV_FUZZ_ITERS")?.toIntOrNull() ?: 300

    private fun resource(name: String): ByteArray = Files.readAllBytes(Paths.get("src", "test", "resources", name).toAbsolutePath())

    private fun fixture(name: String): Path = Paths.get("..", "fixtures", name).toAbsolutePath().normalize()

    /** One real `A` frame payload per readable fixture, read with the wire format directly (the client hides raw bytes). */
    private fun capturePage(file: String): ByteArray {
        val process = ProcessBuilder(System.getProperty("bdfv.sidecar.path")).redirectError(ProcessBuilder.Redirect.DISCARD).start()
        try {
            val quoted = com.google.gson.JsonPrimitive(fixture(file).toString())
            process.outputStream.write(
                ("""{"id":1,"cmd":"open","path":$quoted}""" + "\n" + """{"id":2,"cmd":"page","offset":0,"limit":500}""" + "\n")
                    .toByteArray(),
            )
            process.outputStream.flush()
            val input = DataInputStream(process.inputStream.buffered())
            repeat(10) {
                val len = input.readInt()
                val kind = input.read().toChar()
                val payload = ByteArray(len).also { input.readFully(it) }
                if (kind == 'A') return payload
            }
            throw AssertionError("no arrow frame for $file")
        } finally {
            process.destroyForcibly()
        }
    }

    private fun pages(): Map<String, ByteArray> {
        val m = linkedMapOf("flat-page.arrow" to resource("flat-page.arrow"))
        for (stem in listOf("flat", "nested", "nullable", "logical", "types")) {
            for (ext in listOf("parquet", "avro")) m["$stem.$ext"] = capturePage("$stem.$ext")
        }
        return m
    }

    private fun run(label: String, bytes: ByteArray, tally: Tally) {
        val future = pool.submit(Callable { decoder.decode(bytes) })
        try {
            future.get(20, TimeUnit.SECONDS)
            tally.ok++
        } catch (e: TimeoutException) {
            future.cancel(true)
            fail("$label: decoder did not finish within 20 s")
        } catch (e: ExecutionException) {
            when (val c = e.cause) {
                is ArrowDecodeException -> tally.malformed++
                is IllegalArgumentException -> tally.unsupported++
                else -> throw AssertionError("$label: unexpected ${c?.javaClass?.name}: ${c?.message}", c)
            }
        }
    }

    fun `test unmodified_pages_decode`() {
        val tally = Tally()
        for ((name, bytes) in pages()) run("$name unmodified", bytes, tally)
        assertEquals(11, tally.ok)
        assertEquals(0, tally.malformed + tally.unsupported)
    }

    fun `test every_truncation_of_the_committed_page_is_a_typed_failure`() {
        val page = resource("flat-page.arrow")
        val tally = Tally()
        for (n in 0 until page.size) run("flat-page.arrow cut at $n", page.copyOf(n), tally)
        // Dropping only the end-of-stream marker (the last 4 or 8 bytes) still leaves every batch intact.
        assertTrue("some truncations are rejected (${tally.malformed})", tally.malformed > page.size / 2)
    }

    fun `test every_byte_of_the_committed_page_corrupted_in_several_ways`() {
        val page = resource("flat-page.arrow")
        val tally = Tally()
        for (i in page.indices) {
            for (v in intArrayOf(0x00, 0xFF, 0x7F, 0x80)) {
                val m = page.copyOf().also { it[i] = v.toByte() }
                run("flat-page.arrow byte $i = $v", m, tally)
            }
            for (bit in 0 until 8) {
                val m = page.copyOf().also { it[i] = (it[i].toInt() xor (1 shl bit)).toByte() }
                run("flat-page.arrow byte $i bit $bit", m, tally)
            }
        }
        assertTrue("some corruptions are rejected (${tally.malformed})", tally.malformed > 0)
    }

    /** Regression: this byte is inside a string offset buffer; Arrow then sized a byte array from garbage (OutOfMemoryError). */
    fun `test corrupt_string_offsets_are_rejected_not_an_out_of_memory_error`() {
        val page = resource("flat-page.arrow").also { it[1031] = 0x7F }
        val e = try {
            decoder.decode(page)
            fail("expected ArrowDecodeException")
            return
        } catch (e: ArrowDecodeException) {
            e
        }
        assertTrue(e.message, e.message!!.contains("string offsets"))
    }

    fun `test random_mutations_of_every_fixture_page`() {
        val random = Random(20261211)
        val tally = Tally()
        var cases = 0
        for ((name, page) in pages()) {
            repeat(iterations()) { n ->
                val m = mutate(page, random)
                run("$name mutation #$n", m, tally)
                cases++
            }
        }
        assertTrue(cases >= 11 * iterations())
        assertTrue("mutations are mostly rejected (${tally.malformed} of $cases)", tally.malformed > cases / 4)
    }

    fun `test length_fields_claiming_huge_sizes_do_not_allocate_or_hang`() {
        val page = resource("flat-page.arrow")
        val tally = Tally()
        for (offset in 0..16) {
            for (v in intArrayOf(0x7FFFFFFF, -2, 0x10000000, 0x00FFFFFF)) {
                val m = page.copyOf()
                for (k in 0 until 4) if (offset + k < m.size) m[offset + k] = (v ushr (8 * k)).toByte()
                run("flat-page.arrow length at $offset = $v", m, tally)
            }
        }
    }

    private fun mutate(page: ByteArray, r: Random): ByteArray {
        val m = page.copyOf()
        return when (r.nextInt(6)) {
            0 -> m.also { it[r.nextInt(it.size)] = (it[r.nextInt(it.size)].toInt() xor (1 shl r.nextInt(8))).toByte() }

            1 -> m.also { repeat(1 + r.nextInt(8)) { _ -> it[r.nextInt(it.size)] = r.nextInt(256).toByte() } }

            2 -> m.copyOf(r.nextInt(m.size))

            3 -> m + ByteArray(1 + r.nextInt(64)).also { r.nextBytes(it) }

            4 -> {
                // Overwrite a run with one value.
                val start = r.nextInt(m.size)
                val end = minOf(m.size, start + 1 + r.nextInt(32))
                val v = r.nextInt(256).toByte()
                for (i in start until end) m[i] = v
                m
            }

            else -> {
                // Swap two blocks.
                val a = r.nextInt(m.size)
                val b = r.nextInt(m.size)
                val len = minOf(r.nextInt(16), m.size - maxOf(a, b))
                for (i in 0 until len) {
                    val t = m[a + i]
                    m[a + i] = m[b + i]
                    m[b + i] = t
                }
                m
            }
        }
    }
}
