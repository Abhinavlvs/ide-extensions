package dev.idextensions.bigdatafileviewer

import com.intellij.notification.NotificationType
import junit.framework.TestCase

/** The balloon [exportNotice] picks for every way an export can end. */
class ExportNoticeTest : TestCase() {
    private val path = "/tmp/out.csv"

    private fun ok(rows: Long) = ExportOutcome(Result.success(ExportResult(rows, 10)), processGone = false)

    private fun failed(kind: ErrorKind, message: String, gone: Boolean = false) =
        ExportOutcome(Result.failure(ViewerException(kind, message)), processGone = gone)

    fun `test success reports the rows and the path, even after the session closed`() {
        val expected = NotificationType.INFORMATION to "Exported 1,234 rows to $path"
        assertEquals(expected, exportNotice(ok(1234), path, sessionClosed = false))
        assertEquals(expected, exportNotice(ok(1234), path, sessionClosed = true))
    }

    fun `test a reload or close that killed the export says it stopped`() {
        val stopped = NotificationType.INFORMATION to EXPORT_STOPPED
        assertEquals("Export stopped, no file was written", EXPORT_STOPPED)
        for (outcome in listOf(
            null,
            failed(ErrorKind.CANCELLED, "cancelled"),
            failed(ErrorKind.IO, "sidecar exited", gone = true),
            failed(ErrorKind.IO, "disk full"),
        )) {
            assertEquals(stopped, exportNotice(outcome, path, sessionClosed = true))
        }
    }

    fun `test no outcome is reported neutrally, not as a cancel`() {
        assertEquals(
            NotificationType.WARNING to "Export did not complete; check whether the file was written",
            exportNotice(null, path, sessionClosed = false),
        )
    }

    fun `test cancel, failure and a dead sidecar`() {
        assertEquals(
            NotificationType.INFORMATION to "Export cancelled, no file was written",
            exportNotice(failed(ErrorKind.CANCELLED, "cancelled"), path, sessionClosed = false),
        )
        assertEquals(
            NotificationType.ERROR to "Export failed: disk full",
            exportNotice(failed(ErrorKind.IO, "disk full"), path, sessionClosed = false),
        )
        assertNull("the error view is shown instead", exportNotice(failed(ErrorKind.IO, "gone", gone = true), path, false))
        assertEquals(
            NotificationType.ERROR to "Export failed: bad",
            exportNotice(failed(ErrorKind.CORRUPT, "bad", gone = true), path, sessionClosed = false),
        )
    }
}
