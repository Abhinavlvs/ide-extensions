package dev.idextensions.bigdatafileviewer

import com.google.gson.JsonObject
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import java.nio.ByteBuffer
import java.nio.file.Files
import java.nio.file.Path

/**
 * A shell script standing in for the sidecar, for tests that need a reply the real sidecar will not give on demand (hostile
 * text, a SQL NUL error, a cancel it must answer, a process that dies mid-export). [reply] frames are written to stdout once
 * [readLines] command lines have been read; [after] is any further shell. Delete [files] when done.
 */
internal class FakeSidecar(readLines: Int, replies: List<ByteArray>, after: String = "sleep 30") : AutoCloseable {
    val files = mutableListOf<Path>()
    val script: Path = Files.createTempFile("fake-sidecar", ".sh").also { files.add(it) }

    init {
        val bin = Files.createTempFile("fake-sidecar-replies", ".bin").also { files.add(it) }
        Files.write(bin, replies.fold(ByteArray(0)) { a, b -> a + b })
        val reads = (1..readLines).joinToString("\n") { "read -r line$it" }
        Files.writeString(script, "#!/bin/sh\n$reads\ncat '$bin'\n$after\n")
        script.toFile().setExecutable(true)
    }

    /** A client over the script; created off the EDT as the client requires. */
    fun client(): SidecarClient = runBlocking(Dispatchers.IO) { SidecarClient(script) }

    override fun close() = files.forEach { Files.deleteIfExists(it) }

    companion object {
        fun frame(kind: Char, payload: ByteArray): ByteArray =
            ByteBuffer.allocate(5 + payload.size).putInt(payload.size).put(kind.code.toByte()).put(payload).array()

        fun json(o: JsonObject): ByteArray = frame('J', o.toString().toByteArray())

        /** Reply of `export_text` for request [id]. */
        fun textReply(id: Int, text: String, truncated: Boolean = false): ByteArray = json(
            JsonObject().apply {
                addProperty("id", id)
                addProperty("ok", true)
                addProperty("text", text)
                addProperty("truncated", truncated)
            },
        )

        fun errorReply(id: Int, kind: String, message: String): ByteArray = json(
            JsonObject().apply {
                addProperty("id", id)
                addProperty("ok", false)
                add(
                    "error",
                    JsonObject().apply {
                        addProperty("kind", kind)
                        addProperty("message", message)
                    },
                )
            },
        )
    }
}
