package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.diagnostic.Logger
import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.Project
import kotlinx.coroutines.CancellationException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

internal val EDITOR_LOG: Logger = Logger.getInstance("dev.idextensions.bigdatafileviewer.BigDataEditor")

/** Runs [body] in a cancellable background task with a progress indicator; [onIndicator] sees the indicator (tests cancel it). */
internal fun runCancellableTask(
    project: Project,
    title: String,
    onIndicator: (ProgressIndicator) -> Unit,
    body: (ProgressIndicator) -> Unit,
) {
    ProgressManager.getInstance().run(object : Task.Backgroundable(project, title, true) {
        override fun run(indicator: ProgressIndicator) {
            onIndicator(indicator)
            body(indicator)
        }
    })
}

/**
 * Runs a sidecar call and turns every failure into a [ViewerException] (non-viewer exceptions become `io`).
 * Platform and coroutine cancellation exceptions are rethrown as the platform requires.
 */
internal inline fun <T> viewerResult(block: () -> T): Result<T> = try {
    Result.success(block())
} catch (e: ViewerException) {
    Result.failure(e)
} catch (e: ProcessCanceledException) {
    throw e
} catch (e: CancellationException) {
    throw e
} catch (e: Exception) {
    // Not a sidecar failure: likely a programming error. Keep the stack in idea.log, show a short io message.
    EDITOR_LOG.warn("Unexpected failure while talking to the sidecar", e)
    Result.failure(ViewerException(ErrorKind.IO, e.message ?: e.javaClass.simpleName))
}

/** Sort task body: waits for the model's sort to finish and forwards the user's cancel to the sort request. */
internal fun waitForSort(indicator: ProgressIndicator, client: SidecarClient, session: EditorSession, done: CountDownLatch) {
    val relay = CancelRelay(indicator, client)
    while (!done.await(100, TimeUnit.MILLISECONDS) && !session.closed) relay.poll()
}
