package dev.idextensions.bigdatafileviewer

import com.google.gson.JsonParser
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import org.apache.arrow.memory.BufferAllocator
import org.apache.arrow.memory.RootAllocator
import org.apache.arrow.vector.BigIntVector
import org.apache.arrow.vector.BitVector
import org.apache.arrow.vector.DateDayVector
import org.apache.arrow.vector.FieldVector
import org.apache.arrow.vector.Float4Vector
import org.apache.arrow.vector.Float8Vector
import org.apache.arrow.vector.IntVector
import org.apache.arrow.vector.LargeVarCharVector
import org.apache.arrow.vector.SmallIntVector
import org.apache.arrow.vector.TinyIntVector
import org.apache.arrow.vector.UInt1Vector
import org.apache.arrow.vector.UInt2Vector
import org.apache.arrow.vector.UInt4Vector
import org.apache.arrow.vector.UInt8Vector
import org.apache.arrow.vector.VarCharVector
import org.apache.arrow.vector.VectorSchemaRoot
import org.apache.arrow.vector.dictionary.Dictionary
import org.apache.arrow.vector.dictionary.DictionaryProvider
import org.apache.arrow.vector.ipc.ArrowStreamWriter
import org.apache.arrow.vector.types.pojo.DictionaryEncoding
import org.apache.arrow.vector.types.pojo.Schema
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Arrow IPC decoder tests.
 *
 * Resources `flat-page.arrow` / `flat-page.expected.json` were captured with
 * `plugin/scripts/capture_page.py` from the built sidecar against
 * `fixtures/flat.parquet` (open, then page offset 0 limit 100): the `A` frame
 * payload is stored verbatim; the expected JSON holds the sidecar's column names and
 * rows read independently from the fixture with parquet-tools. Regenerate with:
 *   PYENV_VERSION=3.10.17 python3 scripts/capture_page.py \
 *     ../sidecar/target/debug/bdfv-sidecar $PWD/../fixtures/flat.parquet \
 *     src/test/resources/flat-page.arrow src/test/resources/flat-page.expected.json
 */
class ArrowFrameDecoderTest : BasePlatformTestCase() {
    private fun resource(name: String): ByteArray = javaClass.classLoader.getResourceAsStream(name)!!.use { it.readBytes() }

    /** Writes a one-batch IPC stream from the given vectors. */
    private fun ipc(build: (BufferAllocator) -> List<FieldVector>): ByteArray = RootAllocator().use { alloc ->
        val vectors = build(alloc)
        val root = VectorSchemaRoot(vectors)
        root.setRowCount(vectors.first().valueCount)
        val out = ByteArrayOutputStream()
        ArrowStreamWriter(root, null, out).use {
            it.start()
            it.writeBatch()
            it.end()
        }
        root.close()
        out.toByteArray()
    }

    private fun intVec(a: BufferAllocator, name: String, vararg v: Int?) = IntVector(name, a).also {
        it.allocateNew(v.size)
        v.forEachIndexed { i, x ->
            if (x ==
                null
            ) {
                it.setNull(i)
            } else {
                it.set(i, x)
            }
        }
        it.valueCount = v.size
    }

    private inline fun <reified T : Throwable> expectThrows(block: () -> Unit): T {
        try {
            block()
        } catch (e: Throwable) {
            if (e is T) return e
            throw AssertionError("expected ${T::class.java.simpleName} but got $e", e)
        }
        fail("expected ${T::class.java.simpleName}")
        throw IllegalStateException()
    }

    fun `test decodes_page_frame_from_sidecar_fixture`() {
        val page = ArrowFrameDecoder().decode(resource("flat-page.arrow"))
        val expected = JsonParser.parseString(String(resource("flat-page.expected.json"))).asJsonObject
        assertEquals(expected["columns"].asJsonArray.map { it.asString }, page.columns)
        // The captured JSON pins every value: integers compare as Long, non-integral/float columns as Double.
        val types = listOf("long", "long", "double", "bool", "string") // id, big, score, active, name (flat.parquet)
        val fromJson = expected["rows"].asJsonArray.map { row ->
            row.asJsonArray.mapIndexed { c, e ->
                when (types[c]) {
                    "long" -> e.asLong
                    "double" -> e.asDouble
                    "bool" -> e.asBoolean
                    else -> e.asString
                }
            }
        }
        assertEquals(fromJson, page.rows)
        // Literal spot checks.
        assertEquals(5, page.rows.size)
        assertEquals(listOf(1L, 10000000000L, 1.5, true, "alpha"), page.rows[0])
        assertEquals(listOf(5L, 50L, 7.125, true, "epsilon"), page.rows[4])
        assertEquals(-2.25, page.rows[1][2])
        assertEquals(-30L, page.rows[2][1])
    }

    fun `test nulls_and_widths_decode`() {
        val bytes = ipc { a ->
            val i = intVec(a, "i", 7, null)
            val s = SmallIntVector("s", a).also {
                it.allocateNew(2)
                it.set(0, 3)
                it.set(1, 4)
                it.valueCount = 2
            }
            val b = BitVector("b", a).also {
                it.allocateNew(2)
                it.setNull(0)
                it.set(1, 1)
                it.valueCount = 2
            }
            val t = VarCharVector("t", a).also {
                it.allocateNew(2)
                it.setSafe(0, "x".toByteArray())
                it.setNull(1)
                it.valueCount = 2
            }
            val l = BigIntVector("l", a).also {
                it.allocateNew(2)
                it.set(0, -1)
                it.setNull(1)
                it.valueCount = 2
            }
            val f = Float8Vector("f", a).also {
                it.allocateNew(2)
                it.setNull(0)
                it.set(1, 2.5)
                it.valueCount = 2
            }
            listOf(i, s, b, t, l, f)
        }
        val page = ArrowFrameDecoder().decode(bytes)
        assertEquals(listOf("i", "s", "b", "t", "l", "f"), page.columns)
        assertEquals(
            listOf(listOf(7L, 3L, null, "x", -1L, null), listOf(null, 4L, true, null, null, 2.5)),
            page.rows,
        )
    }

    fun `test wider_types_decode`() {
        val bytes = ipc { a ->
            listOf(
                TinyIntVector("i8", a).also {
                    it.allocateNew(1)
                    it.set(0, -5)
                    it.valueCount = 1
                },
                UInt1Vector("u8", a).also {
                    it.allocateNew(1)
                    it.set(0, 255.toByte().toInt())
                    it.valueCount = 1
                },
                UInt2Vector("u16", a).also {
                    it.allocateNew(1)
                    it.set(0, 65535)
                    it.valueCount = 1
                },
                UInt4Vector("u32", a).also {
                    it.allocateNew(1)
                    it.set(0, -1)
                    it.valueCount = 1
                },
                UInt8Vector("u64", a).also {
                    it.allocateNew(1)
                    it.set(0, Long.MAX_VALUE)
                    it.valueCount = 1
                },
                Float4Vector("f4", a).also {
                    it.allocateNew(1)
                    it.set(0, 1.1f)
                    it.valueCount = 1
                },
                LargeVarCharVector("lu", a).also {
                    it.allocateNew(1)
                    it.setSafe(0, "big".toByteArray())
                    it.valueCount = 1
                },
            )
        }
        val page = ArrowFrameDecoder().decode(bytes)
        // Float4 is shown by its shortest decimal form (1.1), not the widened 1.100000023841858.
        assertEquals(listOf(listOf(-5L, 255L, 65535L, 4294967295L, Long.MAX_VALUE, 1.1, "big")), page.rows)
    }

    fun `test uint64_above_long_max_keeps_the_exact_unsigned_value`() {
        val bytes = ipc { a ->
            listOf(
                UInt8Vector("u64", a).also {
                    it.allocateNew(3)
                    it.set(0, -1L) // 2^64-1
                    it.set(1, Long.MAX_VALUE)
                    it.set(2, Long.MIN_VALUE) // 2^63
                    it.valueCount = 3
                },
            )
        }
        val rows = ArrowFrameDecoder().decode(bytes).rows.map { it[0] }
        assertEquals(
            listOf<Any?>(java.math.BigInteger("18446744073709551615"), Long.MAX_VALUE, java.math.BigInteger("9223372036854775808")),
            rows,
        )
    }

    fun `test unsupported_type_names_the_arrow_type`() {
        val bytes = ipc { a ->
            listOf(
                DateDayVector("d", a).also {
                    it.allocateNew(1)
                    it.set(0, 1)
                    it.valueCount = 1
                },
            )
        }
        val e = expectThrows<IllegalArgumentException> { ArrowFrameDecoder().decode(bytes) }
        assertTrue(e.message, e.message!!.contains("Date"))
        assertTrue(e.message, e.message!!.contains("'d'"))
    }

    fun `test zero_row_batch`() {
        val page = ArrowFrameDecoder().decode(ipc { a -> listOf(intVec(a, "i")) })
        assertEquals(listOf("i"), page.columns)
        assertEquals(emptyList<List<Any?>>(), page.rows)
    }

    fun `test zero_column_schema`() {
        val bytes = RootAllocator().use {
            val root = VectorSchemaRoot(Schema(emptyList()), emptyList(), 3)
            val out = ByteArrayOutputStream()
            ArrowStreamWriter(root, null, out).use { w ->
                w.start()
                w.writeBatch()
                w.end()
            }
            out.toByteArray()
        }
        val page = ArrowFrameDecoder().decode(bytes)
        assertEquals(emptyList<String>(), page.columns)
        assertEquals(List(3) { emptyList<Any?>() }, page.rows)
    }

    fun `test schema_without_batches`() {
        val bytes = RootAllocator().use { a ->
            val vs = listOf<FieldVector>(intVec(a, "i"))
            val root = VectorSchemaRoot(vs)
            val out = ByteArrayOutputStream()
            ArrowStreamWriter(root, null, out).use { w ->
                w.start()
                w.end()
            }
            root.close()
            out.toByteArray()
        }
        val page = ArrowFrameDecoder().decode(bytes)
        assertEquals(listOf("i"), page.columns)
        assertTrue(page.rows.isEmpty())
    }

    fun `test several_batches_keep_order_and_count`() {
        val bytes = RootAllocator().use { a ->
            val v = IntVector("i", a)
            val root = VectorSchemaRoot(listOf<FieldVector>(v))
            val out = ByteArrayOutputStream()
            ArrowStreamWriter(root, null, out).use { w ->
                w.start()
                var n = 0
                for (size in listOf(3, 1, 4)) {
                    v.allocateNew(size)
                    for (k in 0 until size) v.set(k, n++)
                    v.valueCount = size
                    root.rowCount = size
                    w.writeBatch()
                }
                w.end()
            }
            root.close()
            out.toByteArray()
        }
        val page = ArrowFrameDecoder().decode(bytes)
        assertEquals((0L until 8L).map { listOf(it) }, page.rows)
    }

    private fun le(v: Int) = byteArrayOf(v.toByte(), (v shr 8).toByte(), (v shr 16).toByte(), (v shr 24).toByte())

    fun `test malformed_bytes_fail_fast_without_large_allocations`() {
        val good = resource("flat-page.arrow")
        val cont = le(-1)
        val cases = listOf(
            "truncated-half" to good.copyOf(good.size / 2),
            "truncated-short" to good.copyOf(10),
            "truncated-mid-body" to good.copyOf(good.size - 12),
            "empty" to ByteArray(0),
            "garbage" to ByteArray(200) { (it * 31 + 7).toByte() },
            "length-larger-than-remaining" to cont + le(Int.MAX_VALUE) + ByteArray(16),
            "negative-length" to cont + le(Int.MIN_VALUE + 5) + ByteArray(16),
            "length-just-past-end" to cont + le(17) + ByteArray(16),
            "continuation-only" to cont,
            // first message intact, second message's length field corrupted
            "second-message-length-huge" to good.copyOf().also {
                val firstLen = ByteBuffer.wrap(good).order(ByteOrder.LITTLE_ENDIAN).getInt(4)
                val second = 8 + firstLen
                le(Int.MAX_VALUE).copyInto(it, second + 4)
            },
        )
        for ((name, bytes) in cases) {
            val start = System.nanoTime()
            expectThrows<ArrowDecodeException> { ArrowFrameDecoder().decode(bytes) }
            assertTrue("$name took too long", System.nanoTime() - start < 5_000_000_000L)
        }
    }

    fun `test dictionary_encoded_field_is_rejected`() {
        val bytes = RootAllocator().use { a ->
            val dictVec = VarCharVector("d", a).also {
                it.allocateNew(1)
                it.setSafe(0, "a".toByteArray())
                it.valueCount = 1
            }
            val enc = DictionaryEncoding(1L, false, null)
            val provider = DictionaryProvider.MapDictionaryProvider(Dictionary(dictVec, enc))
            val plain = VarCharVector("c", a).also {
                it.allocateNew(1)
                it.setSafe(0, "a".toByteArray())
                it.valueCount = 1
            }
            val encoded = org.apache.arrow.vector.dictionary.DictionaryEncoder.encode(plain, provider.lookup(1L))
            plain.close()
            val root = VectorSchemaRoot(listOf<FieldVector>(encoded as FieldVector))
            val out = ByteArrayOutputStream()
            ArrowStreamWriter(root, provider, out).use { w ->
                w.start()
                w.writeBatch()
                w.end()
            }
            root.close()
            dictVec.close()
            out.toByteArray()
        }
        val e = expectThrows<IllegalArgumentException> { ArrowFrameDecoder().decode(bytes) }
        assertTrue(e.message, e.message!!.contains("dictionary"))
    }
}
