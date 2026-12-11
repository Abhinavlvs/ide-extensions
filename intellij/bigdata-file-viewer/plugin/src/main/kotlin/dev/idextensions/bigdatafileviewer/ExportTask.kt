package dev.idextensions.bigdatafileviewer

import com.intellij.notification.NotificationType
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.vfs.LocalFileSystem
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** What the Export Data dialog asks the editor to write: [path] is the target file, [overwrite] is set once the user agreed to replace it. */
internal data class ExportRequest(val format: ExportFormat, val options: ExportOptions, val path: String, val overwrite: Boolean)

/**
 * Deletes the sidecar's temp file of request [requestId] of process [pid] next to [target] (`.bdfv-export-<pid>-<id>.tmp`).
 * Only that exact name is touched, and only when it is a regular file (a symlink or directory of that name is left alone).
 * Returns true when a file was deleted. The sidecar removes its temp file itself on every ordinary failure; this is for
 * the case where the process died before it could.
 */
internal fun cleanupExportTemp(target: Path, pid: Long, requestId: Int): Boolean {
    val dir = target.toAbsolutePath().parent ?: return false
    val temp = dir.resolve(".bdfv-export-$pid-$requestId.tmp")
    return try {
        if (Files.isRegularFile(temp, LinkOption.NOFOLLOW_LINKS)) Files.deleteIfExists(temp) else false
    } catch (e: java.io.IOException) {
        EDITOR_LOG.warn("could not delete leftover export temp file $temp", e)
        false
    }
}

/** How an export ended: the [result] and whether the sidecar process is gone (then the editor shows the error view). */
internal class ExportOutcome(val result: Result<ExportResult>, val processGone: Boolean)

/** Text of the export balloon after a Reload or close ended the editor's session first. */
internal const val EXPORT_STOPPED = "Export stopped, no file was written"

/** Text of the export balloon when no outcome came back (an unexpected exception, possibly after the file was renamed). */
internal const val EXPORT_UNKNOWN = "Export did not complete; check whether the file was written"

/**
 * The balloon for an export that ended with [outcome] (null: the task ended without one) to [path], or null when the
 * editor should show the error view instead (the sidecar died). [sessionClosed]: a Reload or close ended the session
 * meanwhile, so there is no error view to show; anything but a success is then reported as stopped.
 */
internal fun exportNotice(outcome: ExportOutcome?, path: String, sessionClosed: Boolean): Pair<NotificationType, String>? {
    val ok = outcome?.result?.getOrNull()
    if (ok != null) return NotificationType.INFORMATION to "Exported ${"%,d".format(ok.rows)} rows to $path"
    if (sessionClosed) return NotificationType.INFORMATION to EXPORT_STOPPED
    if (outcome == null) return NotificationType.WARNING to EXPORT_UNKNOWN
    val e = outcome.result.exceptionOrNull() as? ViewerException
        ?: return NotificationType.ERROR to "Export failed: ${outcome.result.exceptionOrNull()?.message ?: "unknown error"}"
    return when {
        e.kind == ErrorKind.CANCELLED -> NotificationType.INFORMATION to "Export cancelled, no file was written"
        e.kind == ErrorKind.IO && outcome.processGone -> null
        else -> NotificationType.ERROR to "Export failed: ${e.message ?: e.kind.wire}"
    }
}

/**
 * Runs [request] in the sidecar from a background progress task and waits for it. The user's cancel of [indicator] is
 * forwarded to the sidecar (no file is left behind); progress shows the rows written. When the sidecar process is gone
 * afterwards, its leftover temp file next to the target is removed. On success the target is refreshed in the VFS (public
 * `LocalFileSystem` API, off the EDT as it does a synchronous refresh) so an open copy of it reloads.
 */
internal fun runExportToFile(indicator: ProgressIndicator, client: SidecarClient, request: ExportRequest): ExportOutcome {
    val requestId = AtomicInteger(0)
    val result = viewerResult {
        awaitCancellable(indicator, client) {
            client.export(
                request.format,
                request.options,
                request.path,
                request.overwrite,
                onProgress = { rows -> indicator.text2 = "%,d rows written".format(rows) },
                onStart = { requestId.set(it) },
            )
        }
    }
    // The failure of a dying process can reach us a moment before the process reports its exit.
    val gone = result.isFailure && (!client.process.isAlive || client.process.waitFor(PROCESS_EXIT_GRACE_MS, TimeUnit.MILLISECONDS))
    if (gone && requestId.get() != 0) cleanupExportTemp(Paths.get(request.path), client.process.pid(), requestId.get())
    if (result.isSuccess) LocalFileSystem.getInstance().refreshAndFindFileByNioFile(Paths.get(request.path))
    return ExportOutcome(result, gone)
}

private const val PROCESS_EXIT_GRACE_MS = 200L
