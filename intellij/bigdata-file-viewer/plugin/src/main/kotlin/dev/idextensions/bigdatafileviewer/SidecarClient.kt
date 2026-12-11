package dev.idextensions.bigdatafileviewer

import com.google.gson.JsonObject
import com.google.gson.JsonParser
import com.intellij.openapi.Disposable
import com.intellij.openapi.diagnostic.Logger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Path
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import javax.swing.SwingUtilities

internal data class ColumnInfo(val name: String, val type: String)

internal data class OpenInfo(
    val format: String,
    val columns: List<ColumnInfo>,
    val rows: Long?,
    val loaded: Long,
    val capped: Boolean,
    val matched: Long = loaded,
)

/** Reply of `load_all`: rows now held by the sidecar, whether more remain in the file, and how many match the active filter. */
internal data class LoadResult(val loaded: Long, val capped: Boolean, val matched: Long = loaded)

/**
 * Failure category, the Kotlin side of the sidecar's `ViewerError` (wire names in [wire]). The reply reader parses the
 * wire string once with [fromWire]; everything after it works with the enum.
 */
internal enum class ErrorKind(val wire: String) {
    CORRUPT("corrupt"),
    UNSUPPORTED_CODEC("unsupported_codec"),
    EMPTY("empty"),
    IO("io"),
    CANCELLED("cancelled"),
    ;

    companion object {
        /** The kind named [wire], or null when it is not one this plugin knows. */
        fun fromWire(wire: String?): ErrorKind? = entries.firstOrNull { it.wire == wire }
    }
}

/** Failure reported by the sidecar or the transport. */
internal class ViewerException(val kind: ErrorKind, message: String, cause: Throwable? = null) : RuntimeException(message, cause)

/**
 * Turns the `error` object of a sidecar reply into a [ViewerException]. A kind this plugin does not know becomes
 * [ErrorKind.IO] (the generic failure view) and the raw string stays in the message, so nothing is lost.
 */
internal fun viewerExceptionFromReply(kindWire: String?, message: String?): ViewerException {
    val text = message ?: "unknown sidecar error"
    val kind = ErrorKind.fromWire(kindWire)
    return when {
        kind != null -> ViewerException(kind, text)
        kindWire == null -> ViewerException(ErrorKind.IO, text)
        else -> ViewerException(ErrorKind.IO, "[unrecognized error kind '$kindWire'] $text")
    }
}

/**
 * Talks to one `bdfv-sidecar` child process over stdio (JSON command lines in, length-prefixed `J`/`A` frames out).
 *
 * [env] is added to the child's environment (tests use it to set `BDFV_CAP_ROWS`).
 *
 * Threading: the public suspend functions must not run on the EDT (asserted). One daemon reader thread parses
 * frames and completes pending requests by id; stderr is drained on another daemon thread and logged. Writes
 * to stdin are serialized. The sidecar runs session commands in arrival order, so callers may issue
 * open/sort/page back to back.
 *
 * Cancelling a request: [lastLongRequestId] holds the id of the most recent open, sort, filter, load_all or export request (page
 * fetches do not change it). It is assigned synchronously, before the command is written, so the UI can read it on
 * another thread and pass it to [cancel]; scrolling during a long request cannot redirect the cancel. Cancelling
 * the coroutine of a suspended call also sends the cancel for that request automatically. There are no hidden
 * timeouts.
 *
 * After the process dies or a framing error occurs the client is unusable: pending and later calls throw
 * `ViewerException(ErrorKind.IO, ...)`.
 */
internal class SidecarClient(
    binary: Path,
    env: Map<String, String> = emptyMap(),
    /** Largest frame payload the client will buffer; tests lower it. See [MAX_FRAME]. */
    private val maxFrameBytes: Int = MAX_FRAME,
) : Disposable,
    PageSource {
    /** One request waiting for its reply; [onProgress] gets its `progress` frames on the reader thread. */
    private class Pending(val onProgress: ((Long) -> Unit)? = null) {
        val result = CompletableDeferred<Reply>()
    }

    private class Reply(val json: JsonObject, val arrow: ByteArray?)

    private val log = Logger.getInstance(SidecarClient::class.java)
    private val decoder = ArrowFrameDecoder()
    private val ids = AtomicInteger(0)
    private val pending = ConcurrentHashMap<Int, Pending>()

    // All stdin writes go through this single daemon thread, so cancel() never blocks the caller (it may be the EDT).
    private val writer: ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "bdfv-sidecar-writer").apply { isDaemon = true }
    }
    private val sendLock = Any()
    private val failLock = Any()
    private val disposed = AtomicBoolean(false)

    @Volatile
    private var failure: ViewerException? = null

    /** Id of the most recently issued request of any kind (pages included). 0 before the first request. For tests; the UI cancels through [lastLongRequestId]. */
    @Volatile
    internal var lastRequestId: Int = 0
        private set

    /**
     * Id of the most recent open, sort, filter, load_all or export request (page fetches and export_text do not change it). Cancelling from the UI
     * targets this id, so scrolling (page fetches) during a long request cannot redirect the cancel.
     */
    @Volatile
    var lastLongRequestId: Int = 0
        private set

    /** Test hook: when set, every id passed to [cancel] is appended. Null (no recording) in production. */
    @Volatile
    internal var cancelTargets: java.util.concurrent.CopyOnWriteArrayList<Int>? = null

    internal val process: Process
    private val stdin: OutputStream

    /** Requests still waiting for their reply. For tests. */
    internal val pendingCount: Int get() = pending.size

    init {
        // Starting the process blocks briefly: create the client off the EDT.
        checkNotOnEdt("create the sidecar client")
        process = try {
            ProcessBuilder(binary.toString()).redirectErrorStream(false).apply { environment().putAll(env) }.start()
        } catch (e: IOException) {
            throw ViewerException(ErrorKind.IO, "Could not start the sidecar ($binary): ${e.message}")
        }
        stdin = process.outputStream
        daemon("bdfv-sidecar-stderr") {
            try {
                drainStderr(process.errorStream, {
                    log.warn("sidecar stderr: $it")
                }, { log.warn("sidecar stderr: $it more line(s) dropped") })
            } catch (_: IOException) {
                // The process is gone; nothing more to read.
            }
        }
        daemon("bdfv-sidecar-reader") { readLoop() }
    }

    suspend fun open(path: String): OpenInfo {
        val r = request(long = true) { """{"id":$it,"cmd":"open","path":${quote(path)}}""" }.json
        try {
            val cols = r.getAsJsonArray("columns").map {
                val o = it.asJsonObject
                ColumnInfo(o.get("name").asString, o.get("type").asString)
            }
            return OpenInfo(
                format = r.get("format").asString,
                columns = cols,
                rows = r.get("rows")?.takeIf { !it.isJsonNull }?.asLong,
                loaded = r.get("loaded").asLong,
                capped = r.get("capped").asBoolean,
                matched = r.get("matched").asLong,
            )
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "malformed open reply from sidecar: $e")
        }
    }

    override suspend fun page(offset: Int, limit: Int): DecodedPage {
        val reply = request { """{"id":$it,"cmd":"page","offset":$offset,"limit":$limit}""" }
        try {
            return decoder.decode(reply.arrow ?: throw ViewerException(ErrorKind.IO, "page reply has no data"))
        } catch (e: ViewerException) {
            throw e
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "Could not decode page: ${e.message}")
        }
    }

    override suspend fun sort(column: String?, desc: Boolean) {
        val col = if (column == null) "null" else quote(column)
        val dir = if (desc) "desc" else "asc"
        request(long = true) { """{"id":$it,"cmd":"sort","column":$col,"dir":"$dir"}""" }
    }

    override suspend fun filter(filters: List<ColumnFilter>): FilterResult {
        val arr = com.google.gson.JsonArray()
        for (f in filters) {
            arr.add(
                JsonObject().apply {
                    addProperty("column", f.column)
                    addProperty("op", f.op.wire)
                    addProperty("value", f.value)
                    addProperty("value2", f.value2)
                    addProperty("ignore_case", f.ignoreCase)
                },
            )
        }
        val r = request(long = true) {
            JsonObject().apply {
                addProperty("id", it)
                addProperty("cmd", "filter")
                add("filters", arr)
            }.toString()
        }.json
        try {
            return FilterResult(r.get("matched").asLong, r.get("loaded").asLong)
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "malformed filter reply from sidecar: $e")
        }
    }

    /** Loads the remaining rows (up to the sidecar's budget). Returns how many rows it now holds and whether it is still capped. */
    suspend fun loadAll(): LoadResult {
        val r = request(long = true) { """{"id":$it,"cmd":"load_all"}""" }.json
        try {
            return LoadResult(r.get("loaded").asLong, r.get("capped").asBoolean, r.get("matched").asLong)
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "malformed load_all reply from sidecar: $e")
        }
    }

    /**
     * Writes the current view (filter, then sort) to the file [path] in [format]. The sidecar writes a temp file next to
     * the target and renames it; it refuses an existing target unless [overwrite], symlinks, non-regular files and the
     * open file itself (all [ErrorKind.IO]). [onProgress] gets the rows written so far (non-decreasing, at most about 10
     * calls a second) on the client's reader thread, so it must be quick and must not block. [onStart] gets the request
     * id before the command is sent, for [cancel]; a cancelled export throws [ErrorKind.CANCELLED] and leaves no file.
     *
     * [onStart] runs on the calling thread while the client holds its send lock: it must return at once and must not
     * block, hand off to the EDT synchronously (`invokeAndWait`), or cancel its own id (store the id and cancel later).
     */
    suspend fun export(
        format: ExportFormat,
        options: ExportOptions,
        path: String,
        overwrite: Boolean,
        onProgress: (Long) -> Unit = {},
        onStart: (Int) -> Unit = {},
    ): ExportResult {
        val r = request(long = true, onProgress = onProgress, onStart = onStart) {
            JsonObject().apply {
                addProperty("id", it)
                addProperty("cmd", "export")
                addProperty("format", format.wire)
                addProperty("path", path)
                add("options", optionsJson(options))
                addProperty("overwrite", overwrite)
            }.toString()
        }.json
        try {
            return ExportResult(r.get("rows_written").asLong, r.get("bytes").asLong)
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "malformed export reply from sidecar: $e")
        }
    }

    /**
     * The export as text: at most [maxRows] rows (all when null) and [maxBytes] bytes (the sidecar's 16 MiB cap when
     * null). Not a long request: it does not change [lastLongRequestId]. [onStart] gets the request id before the
     * command is sent, so a newer preview can [cancel] the one it supersedes.
     *
     * [onStart] runs on the calling thread while the client holds its send lock: it must return at once and must not
     * block, hand off to the EDT synchronously (`invokeAndWait`), or cancel its own id. Cancelling the superseded
     * preview's id from it is fine.
     */
    suspend fun exportText(
        format: ExportFormat,
        options: ExportOptions,
        maxRows: Int?,
        maxBytes: Int?,
        onStart: (Int) -> Unit = {},
    ): ExportText {
        val r = request(onStart = onStart) {
            JsonObject().apply {
                addProperty("id", it)
                addProperty("cmd", "export_text")
                addProperty("format", format.wire)
                add("options", optionsJson(options))
                if (maxRows != null) addProperty("max_rows", maxRows)
                if (maxBytes != null) addProperty("max_bytes", maxBytes)
            }.toString()
        }.json
        try {
            return ExportText(r.get("text").asString, r.get("truncated").asBoolean)
        } catch (e: RuntimeException) {
            throw ViewerException(ErrorKind.IO, "malformed export_text reply from sidecar: $e")
        }
    }

    private fun optionsJson(o: ExportOptions) = JsonObject().apply {
        addProperty("header", o.header)
        addProperty("row_header", o.rowHeader)
        addProperty("transpose", o.transpose)
        addProperty("neutralise_formulas", o.neutraliseFormulas)
        if (o.tableName != null) addProperty("table_name", o.tableName)
        addProperty("rows_per_statement", o.rowsPerStatement)
    }

    /**
     * Fire and forget and never blocks (safe on the EDT): enqueues the cancel for the writer thread. The sidecar then
     * fails request [requestId] with `cancelled` (or it completes if it was already done).
     */
    fun cancel(requestId: Int) {
        if (failure != null || disposed.get()) return
        cancelTargets?.add(requestId)
        synchronized(sendLock) {
            enqueue("""{"id":${ids.incrementAndGet()},"cmd":"cancel","target":$requestId}""")
        }
    }

    /** Idempotent. Destroys the process; escalates to destroyForcibly after 2 s on a background thread. */
    override fun dispose() {
        if (!disposed.compareAndSet(false, true)) return
        fail(ViewerException(ErrorKind.IO, "sidecar client disposed"))
        writer.shutdownNow()
        process.destroy()
        daemon("bdfv-sidecar-reaper") {
            try {
                if (!process.waitFor(2, TimeUnit.SECONDS)) process.destroyForcibly()
            } catch (_: InterruptedException) {
                process.destroyForcibly()
            }
            try {
                process.inputStream.close()
                process.errorStream.close()
            } catch (_: IOException) {
            }
        }
    }

    private suspend fun request(
        long: Boolean = false,
        onProgress: ((Long) -> Unit)? = null,
        onStart: (Int) -> Unit = {},
        build: (Int) -> String,
    ): Reply {
        checkNotOnEdt("send a sidecar request")
        failure?.let { throw it }
        val p = Pending(onProgress)
        val id: Int
        // Id assignment and enqueue are atomic, so commands reach the sidecar in id order.
        synchronized(sendLock) {
            id = ids.incrementAndGet()
            pending[id] = p
            lastRequestId = id
            if (long) lastLongRequestId = id
            // Re-check after registering so a failure racing with registration cannot strand the request.
            failure?.let {
                pending.remove(id)
                throw it
            }
            // Before the command is written, so a cancel for this id can never precede it. Runs under sendLock: keep it quick.
            try {
                onStart(id)
            } catch (e: Throwable) {
                pending.remove(id)
                throw e
            }
            enqueue(build(id))
        }
        try {
            return p.result.await()
        } catch (e: CancellationException) {
            pending.remove(id)
            cancel(id)
            throw e
        } catch (e: ViewerException) {
            pending.remove(id)
            throw e
        }
    }

    private fun enqueue(line: String) {
        try {
            writer.execute {
                try {
                    stdin.write((line + "\n").toByteArray(Charsets.UTF_8))
                    stdin.flush()
                } catch (e: IOException) {
                    fail(ViewerException(ErrorKind.IO, "sidecar exited unexpectedly (write failed: ${e.message})"))
                }
            }
        } catch (_: RejectedExecutionException) {
            // Disposed: the failure set by dispose() reaches the caller.
        }
    }

    private fun fail(ex: ViewerException) {
        // First failure wins, also when two threads fail the client at once.
        val err = synchronized(failLock) { failure ?: ex.also { failure = it } }
        for (id in pending.keys.toList()) pending.remove(id)?.result?.completeExceptionally(err)
        if (!disposed.get()) process.destroy()
    }

    private fun readLoop() {
        val input = DataInputStream(process.inputStream.buffered())
        var heldId = -1
        var heldJson: JsonObject? = null
        try {
            while (true) {
                val len = try {
                    input.readInt()
                } catch (_: EOFException) {
                    break
                }
                val kind = input.read()
                if (kind < 0) break
                if (len < 0) throw ViewerException(ErrorKind.IO, "malformed sidecar frame: length $len")
                if (len > maxFrameBytes) {
                    // An oversized page (Arrow) frame fails only its own request: the bytes are drained without being
                    // buffered and the client stays usable. Any other oversized frame cannot be attributed: fatal.
                    val held = heldJson
                    if (kind.toChar() != 'A' || held == null) {
                        throw ViewerException(ErrorKind.IO, "malformed sidecar frame: length $len")
                    }
                    input.skipNBytes(len.toLong())
                    heldJson = null
                    pending.remove(heldId)?.result?.completeExceptionally(
                        ViewerException(
                            ErrorKind.IO,
                            "The page is too large to show ($len bytes, limit $maxFrameBytes). The file has very large cells or too many wide columns.",
                        ),
                    )
                    continue
                }
                val payload = ByteArray(len)
                input.readFully(payload)
                when (kind.toChar()) {
                    'J' -> {
                        if (heldJson != null) throw ViewerException(ErrorKind.IO, "malformed sidecar output: missing arrow frame")
                        val json = JsonParser.parseString(String(payload, Charsets.UTF_8)).asJsonObject
                        val id = json.get("id")?.asInt ?: throw ViewerException(ErrorKind.IO, "sidecar frame has no id")
                        when {
                            json.has("progress") -> progress(id, json)

                            json.get("ok")?.asBoolean == true -> {
                                // A page reply (it carries offset and rows) is always followed by an A frame, even when
                                // nobody waits for it any more (cancelled request), so the A frame is consumed and dropped.
                                if (json.has("offset") && json.has("rows")) {
                                    heldId = id
                                    heldJson = json
                                } else {
                                    pending.remove(id)?.result?.complete(Reply(json, null))
                                }
                            }

                            else -> {
                                val err = json.getAsJsonObject("error")
                                val ex = viewerExceptionFromReply(
                                    err?.get("kind")?.takeIf { it.isJsonPrimitive }?.asString,
                                    err?.get("message")?.takeIf { it.isJsonPrimitive }?.asString,
                                )
                                if (id == 0) {
                                    log.warn("sidecar rejected input: ${ex.message}")
                                } else {
                                    pending.remove(id)?.result?.completeExceptionally(ex)
                                }
                            }
                        }
                    }

                    'A' -> {
                        val json = heldJson ?: throw ViewerException(ErrorKind.IO, "malformed sidecar output: unexpected arrow frame")
                        heldJson = null
                        pending.remove(heldId)?.result?.complete(Reply(json, payload))
                    }

                    else -> throw ViewerException(ErrorKind.IO, "malformed sidecar frame kind: $kind")
                }
            }
            fail(ViewerException(ErrorKind.IO, "sidecar exited unexpectedly (output closed)"))
        } catch (e: ViewerException) {
            fail(e)
        } catch (e: IOException) {
            fail(ViewerException(ErrorKind.IO, "sidecar exited unexpectedly (${e.message})"))
        } catch (e: Throwable) {
            // Includes OutOfMemoryError and parse errors: no pending request may be left hanging. Log it with the stack
            // trace, because the user only sees a generic I/O error.
            log.warn("sidecar reader failed", e)
            fail(ViewerException(ErrorKind.IO, "sidecar reader failed: $e", e))
        }
    }

    /** Hands a `progress` frame to its request's callback. A failing callback is logged and does not stop the reader. */
    private fun progress(id: Int, json: JsonObject) {
        val callback = pending[id]?.onProgress ?: return
        val rows = json.get("progress")?.takeIf { it.isJsonPrimitive && it.asJsonPrimitive.isNumber }?.asLong ?: return
        try {
            callback(rows)
        } catch (e: Exception) {
            log.warn("export progress callback failed", e)
        }
    }

    /** Stable-API replacement for the experimental `Application.assertIsNonDispatchThread`. */
    private fun checkNotOnEdt(what: String) {
        check(!SwingUtilities.isEventDispatchThread()) { "Must not $what on the event dispatch thread (it blocks on process I/O)" }
    }

    private fun daemon(name: String, body: () -> Unit) {
        Thread(body, name).apply { isDaemon = true }.start()
    }

    private fun quote(s: String): String = com.google.gson.JsonPrimitive(s).toString()

    companion object {
        /** Largest frame payload the client buffers (256 MiB). The sidecar caps its own frames well below this. */
        const val MAX_FRAME = 256 * 1024 * 1024

        /** Lines of sidecar stderr that reach idea.log per client; the rest is counted, so a hostile file cannot flood it. */
        internal const val MAX_STDERR_LINES = 200

        /** Longest stderr line logged; the rest of a longer line is discarded. */
        internal const val MAX_STDERR_LINE_CHARS = 2000

        /**
         * Reads [input] to its end line by line. The first [maxLines] lines (each cut to [maxLineChars], control
         * characters made visible) go to [onLine]; when more follow, [onDropped] gets their count once at the end.
         * Memory use is bounded by [maxLineChars] whatever the process prints.
         */
        internal fun drainStderr(
            input: java.io.InputStream,
            onLine: (String) -> Unit,
            onDropped: (Int) -> Unit,
            maxLines: Int = MAX_STDERR_LINES,
            maxLineChars: Int = MAX_STDERR_LINE_CHARS,
        ) {
            val reader = input.bufferedReader(Charsets.UTF_8)
            val line = StringBuilder()
            var lines = 0
            var dropped = 0
            var cut = false

            fun finish() {
                if (lines < maxLines) {
                    lines++
                    onLine(visibleEscapes(line.toString().trimEnd('\r')) + if (cut) "…" else "")
                } else {
                    dropped++
                }
                line.setLength(0)
                cut = false
            }
            var pending = false
            while (true) {
                val c = reader.read()
                if (c < 0) break
                if (c == '\n'.code) {
                    finish()
                    pending = false
                    continue
                }
                pending = true
                if (line.length < maxLineChars) line.append(c.toChar()) else cut = true
            }
            if (pending) finish()
            if (dropped > 0) onDropped(dropped)
        }
    }
}
