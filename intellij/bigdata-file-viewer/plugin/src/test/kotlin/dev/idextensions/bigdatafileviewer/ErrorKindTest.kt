package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase

class ErrorKindTest : TestCase() {
    fun `test every wire name parses to its kind and back`() {
        for (k in ErrorKind.entries) assertEquals(k, ErrorKind.fromWire(k.wire))
        assertEquals(setOf("corrupt", "unsupported_codec", "empty", "io", "cancelled"), ErrorKind.entries.map { it.wire }.toSet())
    }

    fun `test the reply reader maps known kinds`() {
        val e = viewerExceptionFromReply("unsupported_codec", "no zstd")
        assertEquals(ErrorKind.UNSUPPORTED_CODEC, e.kind)
        assertEquals("no zstd", e.message)
    }

    fun `test an unknown kind becomes io and keeps the raw string in the message`() {
        val e = viewerExceptionFromReply("Canceled", "stopped")
        assertEquals(ErrorKind.IO, e.kind)
        assertEquals("[unrecognized error kind 'Canceled'] stopped", e.message)
    }

    fun `test a missing kind or message gets safe defaults`() {
        assertEquals(ErrorKind.IO, viewerExceptionFromReply(null, "m").kind)
        assertEquals("m", viewerExceptionFromReply(null, "m").message)
        assertEquals("unknown sidecar error", viewerExceptionFromReply("corrupt", null).message)
    }

    fun `test the error panel has a distinct title for every kind`() {
        val titles = ErrorKind.entries.map { ErrorPanel.titleFor(it) }
        assertEquals(titles.size, titles.toSet().size)
    }
}
