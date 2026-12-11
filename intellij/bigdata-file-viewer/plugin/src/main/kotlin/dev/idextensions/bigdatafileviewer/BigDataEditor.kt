package dev.idextensions.bigdatafileviewer

import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.fileEditor.FileEditor
import com.intellij.openapi.fileEditor.FileEditorState
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.util.UserDataHolderBase
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.openapi.vfs.VirtualFileManager
import com.intellij.openapi.vfs.newvfs.BulkFileListener
import com.intellij.openapi.vfs.newvfs.events.VFileContentChangeEvent
import com.intellij.openapi.vfs.newvfs.events.VFileDeleteEvent
import com.intellij.openapi.vfs.newvfs.events.VFileEvent
import com.intellij.ui.awt.RelativePoint
import com.intellij.ui.components.JBLabel
import com.intellij.util.ui.AsyncProcessIcon
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import java.awt.BorderLayout
import java.awt.FlowLayout
import java.awt.Point
import java.awt.Rectangle
import java.beans.PropertyChangeListener
import java.nio.file.Path
import java.util.concurrent.CountDownLatch
import javax.swing.BoxLayout
import javax.swing.JComponent
import javax.swing.JPanel

/**
 * Read-only grid editor for Avro and Parquet files. Orchestrates the open flow, sorting, filtering, "load all" and
 * export (the Export Data dialog hands its request to [startExport]) and swaps the content between a loading panel, the grid ([GridView] + [StatusBarPanel]) and an [ErrorPanel].
 *
 * Lifetime: every open creates an [EditorSession] (client, model, scope) registered under this editor, so closing
 * the editor, reloading, cancelling or a failure all dispose the sidecar process; closing while the open is still
 * running is safe (the session refuses a client that arrives late and disposes it). Nothing blocks the EDT: the
 * open, sort, filter, load-all and export each run in a cancellable background task ([runCancellableTask]); UI changes are
 * posted with invokeLater. Sort, filter, load-all and export share one busy flag: while one runs the others are ignored.
 *
 * "Load all": the sidecar keeps the session open, so after `load_all` the editor does not call `open` again (that
 * would re-apply the row cap). It builds the new [OpenInfo] from the `load_all` reply (rows loaded, still capped?)
 * and replaces the model, keeping the current sort and filters.
 */
internal class BigDataEditor internal constructor(
    private val project: Project,
    private val file: VirtualFile,
    private val clientFactory: (Path) -> SidecarClient,
    autoStart: Boolean = true,
) : UserDataHolderBase(),
    FileEditor {
    constructor(project: Project, file: VirtualFile) : this(project, file, { SidecarClient(it) })

    private val root = JPanel(BorderLayout())
    private val topBanner = JPanel(BorderLayout())
    private val body = JPanel(BorderLayout())
    private var session: EditorSession? = null

    /** What the editor shows. Every transition goes through [enter], so what is on screen and what is cancelled agree. */
    private sealed interface ViewState {
        /** The open is running (or the editor has not been started yet). */
        data object Loading : ViewState

        /** The grid is showing. [busy] is true while a sort, filter, load-all or export runs; [job] collects the model's notices and errors. */
        class Grid(
            val grid: GridView,
            val status: StatusBarPanel,
            val slot: JPanel,
            val filterSlot: JPanel,
            val info: OpenInfo,
            val job: Job,
            var appliedSort: SortState,
            var appliedFilter: FilterState,
            val loadAllDone: Boolean,
        ) : ViewState {
            var failedSort: SortState? = null
            var failedFilter: FilterState? = null

            @Volatile
            var busy = false
        }

        /** The open or the sidecar failed; the panel offers Retry. */
        class Failed(val panel: ErrorPanel) : ViewState
    }

    private var state: ViewState = ViewState.Loading

    // Test hooks: replace the sidecar calls / page source, and expose the running task's progress indicator.
    internal var openCall: suspend (SidecarClient, String) -> OpenInfo = { c, path -> c.open(path) }
    internal var loadAllCall: suspend (SidecarClient) -> LoadResult = { it.loadAll() }
    internal var pageSourceFor: (SidecarClient) -> PageSource = { it }
    internal var showFilterPopup: (FilterPopup, RelativePoint) -> Unit = { popup, at -> popup.show(at) }

    /** Shows the Export Data dialog and returns true when the user chose Export to File. Tests replace it. */
    internal var showExportDialog: (ExportDialog) -> Boolean = { it.showAndGet() }

    /** Reports the outcome of an export (balloon). [text] is plain text; the default escapes it for the balloon's HTML. Tests record it. */
    internal var exportNotifier: (NotificationType, String) -> Unit = { type, text ->
        if (!project.isDisposed) {
            NotificationGroupManager.getInstance().getNotificationGroup(NOTIFICATION_GROUP)
                .createNotification(StringUtil.escapeXmlEntities(visibleEscapes(text)), type).notify(project)
        }
    }

    @Volatile
    internal var activeIndicator: ProgressIndicator? = null

    private val gridState: ViewState.Grid? get() = state as? ViewState.Grid
    internal val grid: GridView? get() = gridState?.grid
    internal val statusBar: StatusBarPanel? get() = gridState?.status
    internal val errorPanel: ErrorPanel? get() = (state as? ViewState.Failed)?.panel
    internal val client: SidecarClient? get() = session?.client
    internal val isBusy: Boolean get() = gridState?.busy == true
    internal val errorBanner: BannerPanel? get() = gridState?.slot?.components?.firstOrNull() as? BannerPanel
    internal val filterBanner: BannerPanel? get() = gridState?.filterSlot?.components?.firstOrNull() as? BannerPanel
    internal val fileBanner: BannerPanel? get() = topBanner.components.firstOrNull() as? BannerPanel

    /** Leaves the current state (a grid's collector job is cancelled) and makes [next] current. */
    private fun enter(next: ViewState) {
        (state as? ViewState.Grid)?.job?.cancel()
        state = next
    }

    init {
        root.add(topBanner, BorderLayout.NORTH)
        root.add(body, BorderLayout.CENTER)
        ApplicationManager.getApplication().messageBus.connect(this)
            .subscribe(
                VirtualFileManager.VFS_CHANGES,
                object : BulkFileListener {
                    override fun after(events: List<VFileEvent>) {
                        val mine = events.filter { it.file == file }
                        if (mine.any { it is VFileDeleteEvent }) {
                            onUi { showFileBanner("File was deleted from disk.", null) }
                        } else if (mine.any { it is VFileContentChangeEvent }) {
                            onUi { showFileBanner("File changed on disk.", "Reload") }
                        }
                    }
                },
            )
        if (autoStart) startOpen()
    }

    // ---- open flow -------------------------------------------------------------------------------------------

    /** Starts (or restarts) the open flow; only public to tests, which construct with autoStart = false. */
    internal fun startOpen() {
        session?.let { Disposer.dispose(it) }
        val s = EditorSession()
        Disposer.register(this, s)
        session = s
        enter(ViewState.Loading)
        topBanner.removeAll()
        topBanner.revalidate()
        showBody(loadingPanel())
        runCancellableTask(project, "Opening ${visibleEscapes(file.name)}", { activeIndicator = it }) { openInBackground(s, it) }
    }

    private fun openInBackground(s: EditorSession, indicator: ProgressIndicator) {
        var result: Result<OpenInfo>? = null
        try {
            result = viewerResult {
                val client = clientFactory(SidecarLocator.binaryPath())
                if (!s.attach(client)) return
                awaitCancellable(indicator, client) { openCall(client, file.path) }
            }
        } finally {
            // Also runs when a cancellation exception is rethrown: the loading panel must not stay forever.
            onUi {
                if (s.closed) return@onUi
                val opened = result?.getOrNull()
                if (opened != null) {
                    showGrid(s, opened, SortState(), FilterState())
                } else {
                    showFatal(s, result?.exceptionOrNull() as? ViewerException ?: ViewerException(ErrorKind.CANCELLED, "cancelled"))
                }
            }
        }
    }

    private fun showFatal(s: EditorSession, e: ViewerException) {
        s.releaseClient()
        val message = if (e.kind == ErrorKind.CANCELLED) "Loading was cancelled" else e.message ?: e.kind.wire
        val panel = ErrorPanel(e.kind, message) { startOpen() }
        enter(ViewState.Failed(panel))
        showBody(panel)
    }

    // ---- grid ------------------------------------------------------------------------------------------------

    private fun showGrid(s: EditorSession, opened: OpenInfo, sort: SortState, filter: FilterState, afterLoadAll: Boolean = false) {
        val client = s.client ?: return
        val model = PagedTableModel(pageSourceFor(client), opened, s.scope, sort, filter)
        s.attachModel(model)
        val g = GridView(model, ::onHeaderClick, ::onFilterClick, ::openExportDialog).also {
            it.sortState = sort
            it.filterState = filter
        }
        val status = StatusBarPanel(file.path, ::loadAll).also {
            it.onExport = ::openExportDialog
            it.update(opened, loadAllDone = afterLoadAll, matched = matchedFor(filter, model))
            it.setNotice(model.notice.value)
        }
        val slot = JPanel(BorderLayout())
        val filterSlot = JPanel(BorderLayout())
        val banners = JPanel().apply {
            layout = BoxLayout(this, BoxLayout.Y_AXIS)
            add(slot)
            add(filterSlot)
        }
        val content = JPanel(BorderLayout()).apply {
            add(banners, BorderLayout.NORTH)
            add(g, BorderLayout.CENTER)
            add(status, BorderLayout.SOUTH)
        }
        val job = s.scope.launch {
            launch { model.notice.collect { n -> onUi { if (grid?.model === model) status.setNotice(n) } } }
            launch { model.lastError.collect { e -> onUi { if (grid?.model === model) onModelError(s, e) } } }
        }
        enter(
            ViewState.Grid(
                g,
                status,
                slot,
                filterSlot,
                opened,
                job,
                appliedSort = sort,
                appliedFilter = filter,
                loadAllDone = afterLoadAll,
            ),
        )
        showFilterBanner(filter)
        client.process.onExit().thenRun {
            onUi {
                if (!s.closed &&
                    grid?.model === model
                ) {
                    showFatal(s, ViewerException(ErrorKind.IO, "The sidecar process exited unexpectedly."))
                }
            }
        }
        showBody(content)
    }

    private fun onModelError(s: EditorSession, e: ViewerException?) {
        route(s, e, clearBannerWhenBenign = true) {
            val sort = gridState?.failedSort
            val filter = gridState?.failedFilter
            when {
                sort != null -> startSort(sort)
                filter != null -> startFilter(filter)
                else -> grid?.model?.retryFailedPages()
            }
        }
    }

    /**
     * The one place that decides how a failure shows. A benign result (none, or the user's cancel) clears the banner
     * when [clearBannerWhenBenign]; an I/O error with a dead sidecar is fatal (error view, Retry reopens); anything
     * else is a banner whose Retry runs [retry].
     */
    private fun route(s: EditorSession, e: ViewerException?, clearBannerWhenBenign: Boolean, retry: () -> Unit) {
        when {
            e == null || e.kind == ErrorKind.CANCELLED -> if (clearBannerWhenBenign) showBanner(null, null) {}
            e.kind == ErrorKind.IO && s.client?.process?.isAlive != true -> showFatal(s, e)
            else -> showBanner(e.message ?: e.kind.wire, "Retry", retry)
        }
    }

    private fun showBanner(text: String?, action: String?, onAction: () -> Unit) {
        val slot = gridState?.slot ?: return
        slot.removeAll()
        if (text != null) slot.add(BannerPanel(text, action, onAction), BorderLayout.CENTER)
        slot.revalidate()
        slot.repaint()
    }

    // ---- sorting ---------------------------------------------------------------------------------------------

    internal fun onHeaderClick(modelColumn: Int) {
        val st = gridState ?: return
        if (st.busy) return
        startSort(st.appliedSort.click(modelColumn))
    }

    private fun startSort(next: SortState) {
        runModelChange(
            "Sorting ${visibleEscapes(file.name)}",
            before = { it.grid.sortState = next }, // optimistic; reverted if the sort fails
            apply = { model, done -> model.applySort(next, done) },
        ) { st, error ->
            if (error == null) {
                st.appliedSort = next
            } else {
                st.grid.sortState = st.appliedSort
                if (error.kind != ErrorKind.CANCELLED) st.failedSort = next
            }
        }
    }

    /** The grid, session and client a sort, filter, load-all or export works on; made by [beginBusy]. */
    private class Change(val st: ViewState.Grid, val session: EditorSession, val client: SidecarClient)

    /** Marks the editor busy and returns what the change needs, or null when there is no grid, no client or another change runs. */
    private fun beginBusy(): Change? {
        val st = gridState ?: return null
        val s = session ?: return null
        val client = s.client ?: return null
        if (st.busy) return null
        st.busy = true
        return Change(st, s, client)
    }

    /**
     * The shared shape of sort and filter: marks the editor busy, forgets earlier failures, runs [apply] on the model
     * and shows a cancellable progress task named [title] that waits for it and relays the user's cancel. [onResult]
     * runs when the model reports back, after the busy flag is cleared.
     */
    private fun runModelChange(
        title: String,
        before: (ViewState.Grid) -> Unit = {},
        apply: (PagedTableModel, (ViewerException?) -> Unit) -> Unit,
        onResult: (ViewState.Grid, ViewerException?) -> Unit,
    ) {
        val c = beginBusy() ?: return
        c.st.failedSort = null
        c.st.failedFilter = null
        before(c.st)
        val done = CountDownLatch(1)
        apply(c.st.grid.model) { error ->
            c.st.busy = false
            onResult(c.st, error)
            done.countDown()
        }
        runCancellableTask(project, title, { activeIndicator = it }) { waitForSort(it, c.client, c.session, done) }
    }

    // ---- filtering -------------------------------------------------------------------------------------------

    /** Replaces the active filters (an empty state clears them). Ignored while a sort, filter or load-all runs. */
    internal fun applyFilter(next: FilterState) = startFilter(next)

    /** A funnel click: opens the filter popup of [modelColumn] under its header cell. Ignored while a sort, filter or load-all runs. */
    internal fun onFilterClick(modelColumn: Int, headerCell: Rectangle) {
        val st = gridState ?: return
        if (st.busy) return
        val column = st.info.columns.getOrNull(modelColumn) ?: return
        val popup = FilterPopup(column, st.appliedFilter.filters[modelColumn]) { f ->
            gridState?.let { startFilter(it.appliedFilter.with(modelColumn, f)) }
        }
        val header = st.grid.table.tableHeader
        showFilterPopup(popup, RelativePoint(header, Point(headerCell.x, headerCell.y + headerCell.height)))
    }

    private fun startFilter(next: FilterState) {
        val st = gridState ?: return
        if (next.filters.keys.any { it !in st.info.columns.indices }) return // would throw in toWire with busy already set
        runModelChange(
            "Filtering ${visibleEscapes(file.name)}",
            apply = { model, done -> model.applyFilter(next, done) },
        ) { cur, error ->
            if (error == null) {
                cur.appliedFilter = next
                cur.grid.filterState = next
                cur.status.update(cur.info, loadAllDone = cur.loadAllDone, matched = matchedFor(next, cur.grid.model))
                showFilterBanner(next)
            } else if (error.kind != ErrorKind.CANCELLED) {
                cur.failedFilter = next // the previous filter stays applied
            }
        }
    }

    private fun matchedFor(filter: FilterState, model: PagedTableModel): Long? = if (filter.active) model.matchedRows else null

    private fun showFilterBanner(filter: FilterState) {
        val slot = gridState?.filterSlot ?: return
        slot.removeAll()
        if (filter.active) {
            val n = filter.filters.size
            val text = if (n == 1) "1 filter active" else "$n filters active"
            slot.add(BannerPanel(text, "Clear all") { startFilter(FilterState()) }, BorderLayout.CENTER)
        }
        slot.revalidate()
        slot.repaint()
    }

    // ---- load all --------------------------------------------------------------------------------------------

    /** Internal so tests can start it off the EDT (ActionLink holds the write-intent lock while its action runs). */
    internal fun loadAll(then: (LoadResult?) -> Unit = {}) {
        val c = beginBusy()
        if (c == null) {
            then(null)
            return
        }
        val st = c.st
        val s = c.session
        val client = c.client
        val current = st.info
        val sortToKeep = st.appliedSort
        val filterToKeep = st.appliedFilter
        st.status.setLoadingAll(true)
        runCancellableTask(project, "Loading all rows of ${visibleEscapes(file.name)}", { activeIndicator = it }) { indicator ->
            var result: Result<LoadResult>? = null
            try {
                result = viewerResult { awaitCancellable(indicator, client) { loadAllCall(client) } }
            } finally {
                // One recovery path for success, failure, cancel and rethrown cancellation exceptions.
                onUi {
                    st.busy = false
                    if (s.closed) {
                        then(null)
                        return@onUi
                    }
                    val loaded = result?.getOrNull()
                    if (loaded != null) {
                        showGrid(
                            s,
                            current.copy(loaded = loaded.loaded, capped = loaded.capped, matched = loaded.matched),
                            sortToKeep,
                            filterToKeep,
                            afterLoadAll = true,
                        )
                        then(loaded)
                    } else {
                        // Only while this grid is still the current state; after a fatal error or a reopen the status bar is gone.
                        if (state ===
                            st
                        ) {
                            st.status.update(
                                current,
                                loadAllDone = st.loadAllDone,
                                matched = matchedFor(st.appliedFilter, st.grid.model),
                            )
                        }
                        route(s, result?.exceptionOrNull() as? ViewerException, clearBannerWhenBenign = false) { loadAll() }
                        then(null)
                    }
                }
            }
        }
    }

    // ---- export ----------------------------------------------------------------------------------------------

    /** Opens the Export Data dialog over the current (filtered, sorted) view; Export to File runs [startExport]. Ignored while busy. */
    internal fun openExportDialog() {
        val st = gridState ?: return
        val client = session?.client ?: return
        if (st.busy) return
        val info = st.info.copy(matched = st.grid.model.matchedRows)
        val dialog = ExportDialog(project, client, info, file.path, st.appliedFilter.active, loadAllDone = st.loadAllDone) { then ->
            loadAll(then)
        }
        try {
            if (showExportDialog(dialog)) dialog.request?.let { startExport(it) }
        } finally {
            Disposer.dispose(dialog.disposable)
        }
    }

    /**
     * Writes the current view to [request]'s file in a cancellable background task. The editor is busy meanwhile (sort,
     * filter, load-all and a second export are ignored). The outcome is a balloon: `Exported N rows to <path>` or the
     * error; a cancel leaves no file and says so. A dead sidecar becomes the error view. When a Reload or close ended the
     * session meanwhile the balloon says `Export stopped, no file was written` (see [exportNotice]).
     */
    internal fun startExport(request: ExportRequest) {
        val c = beginBusy() ?: return
        runCancellableTask(project, "Exporting ${visibleEscapes(file.name)}", { activeIndicator = it }) { indicator ->
            var result: ExportOutcome? = null
            try {
                result = runExportToFile(indicator, c.client, request)
            } finally {
                onUi {
                    c.st.busy = false
                    reportExport(c.session, request, result)
                }
            }
        }
    }

    private fun reportExport(s: EditorSession, request: ExportRequest, outcome: ExportOutcome?) {
        val notice = exportNotice(outcome, request.path, s.closed)
        if (notice != null) {
            exportNotifier(notice.first, notice.second)
        } else {
            showFatal(s, outcome!!.result.exceptionOrNull() as ViewerException)
        }
    }

    // ---- misc UI ---------------------------------------------------------------------------------------------

    private fun showFileBanner(text: String, action: String?) {
        topBanner.removeAll()
        topBanner.add(BannerPanel(text, action) { startOpen() }, BorderLayout.CENTER)
        topBanner.revalidate()
        topBanner.repaint()
    }

    private fun loadingPanel(): JComponent = JPanel(FlowLayout(FlowLayout.CENTER, 8, 40)).apply {
        add(AsyncProcessIcon("bdfv-loading"))
        add(JBLabel("Opening ${visibleEscapes(file.name)}…"))
    }

    private fun showBody(c: JComponent) {
        body.removeAll()
        body.add(c, BorderLayout.CENTER)
        body.revalidate()
        body.repaint()
    }

    private fun onUi(r: () -> Unit) = ApplicationManager.getApplication().invokeLater(r, ModalityState.any())

    // ---- FileEditor ------------------------------------------------------------------------------------------

    override fun getComponent(): JComponent = root

    override fun getPreferredFocusedComponent(): JComponent = grid?.table ?: root

    override fun getName(): String = "Big Data Viewer"

    override fun getFile(): VirtualFile = file

    override fun setState(state: FileEditorState) {}

    override fun isModified(): Boolean = false

    override fun isValid(): Boolean = file.isValid

    override fun addPropertyChangeListener(listener: PropertyChangeListener) {}

    override fun removePropertyChangeListener(listener: PropertyChangeListener) {}

    private companion object {
        const val NOTIFICATION_GROUP = "Bigdata File Viewer"
    }

    override fun dispose() {
        // The session is registered under this editor and is disposed with it (client process killed).
        gridState?.job?.cancel()
    }
}
