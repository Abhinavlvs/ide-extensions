package dev.idextensions.bigdatafileviewer

import org.apache.arrow.flatbuf.Message
import org.apache.arrow.memory.RootAllocator
import org.apache.arrow.vector.BigIntVector
import org.apache.arrow.vector.BitVector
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
import org.apache.arrow.vector.ipc.ArrowStreamReader
import java.io.ByteArrayInputStream
import java.math.BigInteger
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** A decoded page: column names and row-major values (Boolean, Long, BigInteger for a UInt64 above Long.MAX_VALUE, Double, String or null). */
internal data class DecodedPage(val columns: List<String>, val rows: List<List<Any?>>)

/** Malformed, truncated or otherwise undecodable Arrow IPC bytes (wraps IOException and Arrow runtime errors). */
internal class ArrowDecodeException(message: String, cause: Throwable? = null) : RuntimeException(message, cause)

/**
 * Decodes the sidecar's `A` frame payload (Arrow IPC stream: schema, batches, EOS).
 *
 * Failure contract:
 * - [IllegalArgumentException]: well-formed Arrow that this decoder does not support (a type other than
 *   bool, any-width int, float, Utf8/LargeUtf8; a dictionary-encoded field).
 * - [ArrowDecodeException]: malformed/truncated/empty input or any other failure while reading.
 *
 * Mapping: bool -> Boolean; Int8..Int64 and UInt8..UInt64 -> Long (a UInt64 above Long.MAX_VALUE -> BigInteger, which the
 * grid shows as the exact unsigned number); Float32 -> Double via its shortest
 * decimal form (1.1f shows as 1.1, not 1.100000023841858); Float64 -> Double; Utf8/LargeUtf8 -> String; null -> null.
 * Before Arrow sees the bytes, [validateFraming] walks every message header (schema, each batch, up to
 * EOS) and rejects any message whose metadata or body length is negative or exceeds the bytes remaining, so
 * Arrow never sizes an on-heap metadata buffer from a corrupt length. The [ALLOCATION_LIMIT] (256 MiB) cap
 * applies only to Arrow's off-heap vector allocations (the record batch body buffers).
 */
internal class ArrowFrameDecoder {
    fun decode(ipc: ByteArray): DecodedPage = try {
        validateFraming(ipc)
        RootAllocator(ALLOCATION_LIMIT).use { allocator ->
            ArrowStreamReader(ByteArrayInputStream(ipc), allocator).use { reader ->
                val root = reader.vectorSchemaRoot
                for (f in root.schema.fields) {
                    if (f.dictionary != null) {
                        throw UnsupportedArrowValue("Unsupported dictionary-encoded Arrow field '${f.name}' of type ${f.type}")
                    }
                }
                val columns = root.schema.fields.map { it.name }
                val rows = ArrayList<List<Any?>>()
                while (reader.loadNextBatch()) {
                    val vectors = root.fieldVectors
                    for (r in 0 until root.rowCount) rows.add(vectors.map { value(it, r) })
                }
                DecodedPage(columns, rows)
            }
        }
    } catch (e: IllegalArgumentException) {
        if (e is UnsupportedArrowValue) throw e
        throw ArrowDecodeException("Malformed Arrow IPC data: ${e.message}", e)
    } catch (e: Exception) {
        throw ArrowDecodeException("Malformed Arrow IPC data: ${e.message}", e)
    }

    /** Walks the IPC stream message by message, checking declared lengths against [ipc].size. */
    private fun validateFraming(ipc: ByteArray) {
        val buf = ByteBuffer.wrap(ipc).order(ByteOrder.LITTLE_ENDIAN)
        val size = ipc.size
        var pos = 0
        if (size == 0) throw ArrowDecodeException("Malformed Arrow IPC data: empty input")
        while (pos < size) {
            if (size - pos < 4) throw ArrowDecodeException("Malformed Arrow IPC data: truncated message header at $pos")
            var len = buf.getInt(pos)
            pos += 4
            if (len == -1) { // continuation marker, real length follows
                if (size - pos < 4) throw ArrowDecodeException("Malformed Arrow IPC data: truncated message header at $pos")
                len = buf.getInt(pos)
                pos += 4
            }
            if (len == 0) return // EOS
            if (len < 0 || len > size - pos) {
                throw ArrowDecodeException(
                    "Malformed Arrow IPC data: message length $len at ${pos - 4} exceeds the ${size - pos} bytes remaining",
                )
            }
            val body = Message.getRootAsMessage(
                buf.duplicate().order(ByteOrder.LITTLE_ENDIAN).also {
                    it.position(pos)
                    it.limit(pos + len)
                }.slice().order(ByteOrder.LITTLE_ENDIAN),
            ).bodyLength()
            pos += len
            if (body < 0 || body > size - pos) {
                throw ArrowDecodeException("Malformed Arrow IPC data: body length $body exceeds the ${size - pos} bytes remaining")
            }
            pos += body.toInt()
        }
    }

    private class UnsupportedArrowValue(message: String) : IllegalArgumentException(message)

    private fun value(v: FieldVector, i: Int): Any? {
        if (v.isNull(i)) return null
        return when (v) {
            is BitVector -> v.get(i) != 0

            is TinyIntVector -> v.get(i).toLong()

            is SmallIntVector -> v.get(i).toLong()

            is IntVector -> v.get(i).toLong()

            is BigIntVector -> v.get(i)

            is UInt1Vector -> v.get(i).toLong() and 0xFF

            is UInt2Vector -> v.get(i).code.toLong()

            is UInt4Vector -> v.get(i).toLong() and 0xFFFFFFFFL

            // A UInt64 above Long.MAX_VALUE does not fit a Long: keep the exact unsigned value instead of failing the page.
            is UInt8Vector -> v.get(i).let { x -> if (x >= 0) x else BigInteger(java.lang.Long.toUnsignedString(x)) }

            is Float4Vector -> v.get(i).toString().toDouble()

            is Float8Vector -> v.get(i)

            is VarCharVector -> {
                checkSpan(v, i, v.getStartOffset(i).toLong(), v.getEndOffset(i).toLong(), v.dataBuffer.capacity())
                String(v.get(i), Charsets.UTF_8)
            }

            is LargeVarCharVector -> {
                checkSpan(v, i, v.offsetBuffer.getLong(i * 8L), v.offsetBuffer.getLong((i + 1) * 8L), v.dataBuffer.capacity())
                String(v.get(i), Charsets.UTF_8)
            }

            else -> throw UnsupportedArrowValue(
                "Unsupported Arrow type ${v.field.type} for column '${v.name}'",
            )
        }
    }

    /**
     * Arrow does not validate string offsets: a corrupt offset buffer makes `get` size a byte array from garbage
     * (an OutOfMemoryError, which no `catch (Exception)` sees). This checks one row: its start offset is not negative,
     * its end is not before its start and not past the capacity of the data buffer, so the array `get` allocates is
     * never larger than that buffer. It does not check that offsets increase from row to row, or that they match
     * the buffer's written length; a corrupt but in-bounds offset can still show wrong text, never exhaust memory.
     */
    private fun checkSpan(v: FieldVector, row: Int, start: Long, end: Long, dataBytes: Long) {
        if (start < 0 || end < start || end > dataBytes) {
            throw ArrowDecodeException(
                "Malformed Arrow IPC data: string offsets $start..$end of row $row in column '${v.name}' lie outside its $dataBytes data bytes",
            )
        }
    }

    private companion object {
        const val ALLOCATION_LIMIT = 256L * 1024 * 1024
    }
}
