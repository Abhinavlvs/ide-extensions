package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.Disposable
import com.intellij.openapi.progress.ProgressIndicator
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking

/**
 * One open-file session of the editor: the sidecar client, the model and a coroutine scope. Disposing it (the
 * editor does so on close, reload, failure or cancel) kills the process. A client attached after disposal (the
 * editor was closed while the background open was still starting the process) is disposed immediately.
 */
internal class EditorSession : Disposable {
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    var closed = false
        private set

    @Volatile
    var client: SidecarClient? = null
        private set
    private var model: PagedTableModel? = null

    /** Attaches [c]; false (and [c] disposed) when this session is already closed. */
    @Synchronized
    fun attach(c: SidecarClient): Boolean {
        if (closed) {
            c.dispose()
            return false
        }
        client = c
        return true
    }

    @Synchronized
    fun attachModel(m: PagedTableModel) {
        model?.dispose()
        if (closed) m.dispose() else model = m
    }

    /** Kills the client but keeps the session usable for showing an error. */
    @Synchronized
    fun releaseClient() {
        client?.dispose()
    }

    @Synchronized
    override fun dispose() {
        closed = true
        scope.cancel()
        model?.dispose()
        client?.dispose()
    }
}

/**
 * Cancels the sidecar's current long request (open, sort or load_all; never a page fetch) once the user cancels
 * [indicator]. Call it in a polling loop: if the cancel arrives before the command has been sent, the cancel is
 * repeated when a newer long request id appears.
 */
internal class CancelRelay(private val indicator: ProgressIndicator, private val client: SidecarClient) {
    private var lastSent = -1

    fun poll() {
        if (!indicator.isCanceled) return
        val id = client.lastLongRequestId
        // id 0: no long request has been sent yet; the cancel is sent once one appears.
        if (id != 0 && id != lastSent) {
            lastSent = id
            client.cancel(id)
        }
    }
}

/**
 * Runs [block] (a sidecar call) from a background progress task and waits for it. When the user cancels the
 * [indicator], that request is cancelled in the sidecar (non-blocking) and the call ends with
 * `ViewerException(ErrorKind.CANCELLED)`.
 */
internal fun <T> awaitCancellable(indicator: ProgressIndicator, client: SidecarClient, block: suspend () -> T): T = runBlocking {
    // Detached from runBlocking so a failing call surfaces from await() as its own exception.
    val call = CoroutineScope(Dispatchers.IO).async { block() }
    val relay = CancelRelay(indicator, client)
    while (!call.isCompleted) {
        relay.poll()
        delay(50)
    }
    call.await()
}
