package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.openapi.application.WriteAction
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.cancel
import java.awt.Container
import java.awt.Toolkit
import java.awt.datatransfer.Clipboard
import java.awt.datatransfer.DataFlavor
import java.awt.image.BufferedImage
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import javax.swing.JLabel
import javax.swing.TransferHandler

/**
 * Drives the real editor (created through the provider) against the real debug sidecar. The light test fixture's
 * temp dir is an in-memory file system the sidecar cannot read, so fixtures are copied to a real temp directory and
 * opened through the local file system. Waiting is done by pumping the EDT until a condition holds (30 s deadline).
 */
class BigDataEditorTest : BasePlatformTestCase() {
    private lateinit var dir: Path
    private val editors = mutableListOf<BigDataEditor>()

    override fun setUp() {
        super.setUp()
        dir = Files.createTempDirectory("bdfv-editor-test")
    }

    override fun tearDown() {
        try {
            editors.forEach { Disposer.dispose(it) }
            dir.toFile().deleteRecursively()
        } finally {
            super.tearDown()
        }
    }

    private fun fixturePath(name: String): Path = Paths.get("..", "fixtures", name).toAbsolutePath().normalize()

    private fun projectFile(name: String): VirtualFile {
        val target = dir.resolve(name)
        Files.copy(fixturePath(name), target, java.nio.file.StandardCopyOption.REPLACE_EXISTING)
        return LocalFileSystem.getInstance().refreshAndFindFileByNioFile(target)!!
    }

    private fun open(name: String): BigDataEditor =
        (BigDataEditorProvider().createEditor(project, projectFile(name)) as BigDataEditor).also { editors += it }

    private fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (condition()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(5)
        }
    }

    private fun openGrid(name: String): BigDataEditor = open(name).also { e ->
        waitUntil("grid for $name") { e.grid != null }
        val m = e.grid!!.model
        waitUntil("first page") {
            m.getValueAt(0, 0)
            m.isRowLoaded(0)
        }
    }

    private fun column(m: PagedTableModel, name: String): List<Any?> {
        val c = (0 until m.columnCount).first { m.getColumnName(it) == name }
        waitUntil("column $name loaded") {
            (0 until m.rowCount).forEach { m.getValueAt(it, c) }
            m.isRowLoaded(0)
        }
        return (0 until m.rowCount).map { m.getValueAt(it, c) }
    }

    private fun headerIcon(g: GridView, modelColumn: Int): javax.swing.Icon? {
        val h = g.table.tableHeader
        val c = h.defaultRenderer.getTableCellRendererComponent(g.table, "x", false, false, -1, modelColumn) as JLabel
        return c.icon
    }

    private fun headerIconAtView(g: GridView, viewColumn: Int): javax.swing.Icon? =
        (g.table.tableHeader.defaultRenderer.getTableCellRendererComponent(g.table, "x", false, false, -1, viewColumn) as JLabel).icon

    private fun tracked(bin: Path, env: Map<String, String> = emptyMap()): SidecarClient =
        SidecarClient(bin, env).also { it.cancelTargets = CopyOnWriteArrayList() }

    private fun cappedEditor(): BigDataEditor =
        BigDataEditor(project, projectFile("flat.parquet"), { tracked(it, mapOf("BDFV_CAP_ROWS" to "2")) })
            .also {
                editors += it
                waitUntil("grid") { it.grid != null }
            }

    /** Runs [action] on a pooled thread (in unit-test mode a background task blocks its caller) and returns once it was started. */
    private fun offEdt(action: () -> Unit) {
        com.intellij.openapi.application.ApplicationManager.getApplication().executeOnPooledThread(action)
    }

    private class Flaky(private val d: PageSource) : PageSource {
        @Volatile var sortFailure: Exception? = null

        @Volatile var failPages = false

        @Volatile var filterFailure: Exception? = null

        /** When set, filter() waits for it (cancellably) before running. */
        @Volatile var filterGate: kotlinx.coroutines.CompletableDeferred<Unit>? = null

        val sortCalls = java.util.concurrent.atomic.AtomicInteger()

        override suspend fun page(offset: Int, limit: Int): DecodedPage {
            if (failPages) throw ViewerException(ErrorKind.CORRUPT, "page boom")
            return d.page(offset, limit)
        }
        override suspend fun sort(column: String?, desc: Boolean) {
            sortCalls.incrementAndGet()
            sortFailure?.let { throw it }
            d.sort(column, desc)
        }
        override suspend fun filter(filters: List<ColumnFilter>): FilterResult {
            filterGate?.await()
            filterFailure?.let { throw it }
            return d.filter(filters)
        }
    }

    private fun idAtLeast(value: String, column: Int = 0) = FilterState().with(column, ColumnFilter("", FilterOp.GE, value))

    private fun clickAndSettle(e: BigDataEditor, modelColumn: Int) {
        e.onHeaderClick(modelColumn)
        waitUntil("sort finished") {
            e.grid!!.model.getValueAt(0, 0)
            e.grid!!.model.isRowLoaded(0)
        }
    }

    fun `test shows_grid_for_flat_fixture`() {
        val e = openGrid("flat.parquet")
        val m = e.grid!!.model
        assertEquals(listOf("id", "big", "score", "active", "name"), (0 until m.columnCount).map { m.getColumnName(it) })
        assertEquals(5, m.rowCount)
        val first = (0 until m.columnCount).map { m.getValueAt(0, it) }
        assertEquals(1L, first[0])
        assertEquals("alpha", first[4])
        assertTrue(first[3] is Boolean)
    }

    fun `test header_click_sorts_ascending_then_descending_then_clears`() {
        val e = openGrid("flat.parquet")
        val g = e.grid!!
        val m = g.model
        val score = (0 until m.columnCount).first { m.getColumnName(it) == "score" }
        val original = column(m, "score")
        assertNull(headerIcon(g, score))

        clickAndSettle(e, score)
        val asc = column(m, "score").map { it as Double }
        assertEquals(asc.sorted(), asc)
        assertEquals(SortState(score, false), g.sortState)
        assertSame(AllIcons.General.ArrowUp, headerIcon(g, score))

        clickAndSettle(e, score)
        val desc = column(m, "score").map { it as Double }
        assertEquals(desc.sortedDescending(), desc)
        assertNotSame(asc, desc)
        assertEquals(SortState(score, true), g.sortState)
        assertSame(AllIcons.General.ArrowDown, headerIcon(g, score))

        clickAndSettle(e, score)
        assertEquals(original, column(m, "score"))
        assertEquals(SortState(), g.sortState)
        assertNull(headerIcon(g, score))
    }

    fun `test corrupt_file_shows_error_panel_kind_corrupt`() {
        val e = open("corrupt.parquet")
        waitUntil("error panel") { e.errorPanel != null }
        assertEquals(ErrorKind.CORRUPT, e.errorPanel!!.kind)
        assertEquals("Corrupt file", e.errorPanel!!.titleLabel.text)
        assertNull(e.grid)
    }

    fun `test empty_file_shows_empty_message`() {
        val e = open("empty.parquet")
        waitUntil("error panel") { e.errorPanel != null }
        assertEquals(ErrorKind.EMPTY, e.errorPanel!!.kind)
        assertEquals("Empty file", e.errorPanel!!.titleLabel.text)
    }

    fun `test unsupported_codec_shows_hint`() {
        val e = open("unsupported_codec.parquet")
        waitUntil("error panel") { e.errorPanel != null }
        assertEquals(ErrorKind.UNSUPPORTED_CODEC, e.errorPanel!!.kind)
        assertEquals("Unsupported compression codec", e.errorPanel!!.titleLabel.text)
        assertNotNull(e.errorPanel!!.hintLabel)
    }

    fun `test closing_editor_disposes_client`() {
        val e = openGrid("flat.parquet")
        val client = e.client!!
        assertTrue(client.process.isAlive)
        Disposer.dispose(e)
        waitUntil("process exit") { !client.process.isAlive }
    }

    fun `test closing_while_loading_does_not_leak_process`() {
        val gate = CountDownLatch(1)
        val created = CopyOnWriteArrayList<SidecarClient>()
        val e = BigDataEditor(project, projectFile("flat.parquet"), { bin ->
            SidecarClient(bin).also {
                created += it
                gate.await(30, TimeUnit.SECONDS)
            }
        }, autoStart = false)
        // In unit-test mode a background task blocks its caller, so start the open from a pooled thread.
        com.intellij.openapi.application.ApplicationManager.getApplication().executeOnPooledThread { e.startOpen() }
        waitUntil("client created") { created.size == 1 }
        assertTrue(e.grid == null)
        Disposer.dispose(e) // the open is still in progress
        gate.countDown()
        waitUntil("late client disposed") { !created[0].process.isAlive }
        PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
        assertNull(e.grid)
    }

    fun `test status_bar_shows_format_and_counts`() {
        val e = openGrid("flat.avro")
        val text = e.statusBar!!.summary()
        assertTrue(text, text.contains("flat.avro"))
        assertTrue(text, text.contains("5 rows"))
        assertTrue(text, text.contains("5 columns"))
        assertTrue(text, text.contains("Avro"))
        assertFalse(e.statusBar!!.loadAllLink.isVisible)
        val p = openGrid("flat.parquet")
        assertTrue(p.statusBar!!.summary().contains("Parquet"))
    }

    fun `test capped_file_shows_notice_after_sort_and_load_all_link`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it, mapOf("BDFV_CAP_ROWS" to "2")) })
            .also { editors += it }
        waitUntil("grid") { e.grid != null }
        val status = e.statusBar!!
        assertTrue(status.summary(), status.summary().contains("2 rows loaded of 5"))
        assertTrue(status.loadAllLink.isVisible)
        assertEquals(2, e.grid!!.model.rowCount)

        clickAndSettle(e, 0)
        waitUntil("notice") { status.summary().contains("sorted over first 2 of 5 rows") }

        status.loadAllLink.doClick()
        waitUntil("all rows loaded") { e.statusBar?.summary()?.contains("5 rows") == true && e.statusBar?.loadAllLink?.isVisible == false }
        assertEquals(5, e.grid!!.model.rowCount)
        assertFalse(e.statusBar!!.summary().contains("sorted over"))
        assertEquals(SortState(0, false), e.grid!!.sortState)
    }

    fun `test load_all_that_stays_capped_hides_the_link_because_the_budget_is_reached`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it, mapOf("BDFV_CAP_ROWS" to "2")) })
            .also { editors += it }
        waitUntil("grid") { e.grid != null }
        assertTrue(e.statusBar!!.loadAllLink.isVisible)
        e.loadAllCall = { LoadResult(3, true) } // the sidecar's budget stops at 3 of 5 rows
        e.statusBar!!.loadAllLink.doClick()
        waitUntil("grid rebuilt with 3 rows") { e.grid?.model?.rowCount == 3 }
        assertFalse(e.statusBar!!.loadAllLink.isVisible)
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("3 rows loaded of 5"))
    }

    fun `test sidecar_killed_shows_error_panel`() {
        val e = openGrid("flat.parquet")
        e.client!!.process.destroyForcibly()
        waitUntil("error panel") { e.errorPanel != null }
        assertEquals(ErrorKind.IO, e.errorPanel!!.kind)
        assertNull(e.grid)
        // Retry starts a fresh client.
        e.errorPanel!!.retryButton.doClick()
        waitUntil("grid again") { e.grid != null }
        assertTrue(e.client!!.process.isAlive)
    }

    fun `test retry_after_error_reopens`() {
        val e = open("corrupt.parquet")
        waitUntil("error panel") { e.errorPanel != null }
        Files.copy(fixturePath("flat.parquet"), dir.resolve("corrupt.parquet"), java.nio.file.StandardCopyOption.REPLACE_EXISTING)
        e.errorPanel!!.retryButton.doClick()
        waitUntil("grid after retry") { e.grid != null }
        assertEquals(5, e.grid!!.model.rowCount)
        assertNull(e.errorPanel)
    }

    fun `test file_changed_on_disk_shows_reload_banner`() {
        val e = openGrid("flat.parquet")
        assertNull(e.fileBanner)
        val bytes = Files.readAllBytes(fixturePath("unsupported_codec.parquet"))
        WriteAction.runAndWait<Exception> { e.file.setBinaryContent(bytes) }
        waitUntil("banner") { e.fileBanner != null }
        assertEquals("File changed on disk.", e.fileBanner!!.label.text)
        e.fileBanner!!.actionButton!!.doClick()
        waitUntil("reopened with new content") { e.errorPanel?.kind == ErrorKind.UNSUPPORTED_CODEC }
        assertNull(e.fileBanner)
    }

    fun `test copy_exports_selected_cells_as_tab_separated_text`() {
        val e = openGrid("flat.parquet")
        val t = e.grid!!.table
        t.setRowSelectionInterval(0, 0)
        t.setColumnSelectionInterval(0, 1)
        val clipboard = Clipboard("test")
        t.transferHandler.exportToClipboard(t, clipboard, TransferHandler.COPY)
        val text = clipboard.getData(DataFlavor.stringFlavor) as String
        val m = e.grid!!.model
        assertEquals("${m.getValueAt(0, 0)}\t${m.getValueAt(0, 1)}", text.trim())
    }

    // The headless LafManager exposes no installed themes, so switch through UIManager and JBColor directly. This
    // only reaches JBColor-based colors (UIManager defaults are not reloaded), so it proves painting works in both
    // modes, not that every color differs.
    // IntelliJLaf() is deprecated, but its replacement (LafManager themes) installs the whole IDE theme; this test only needs the
    // light look and feel instance to paint.
    @Suppress("DEPRECATION")
    fun `test dark_and_light_theme_render_without_exception`() {
        val original = javax.swing.UIManager.getLookAndFeel()
        val wasDark = !com.intellij.ui.JBColor.isBright()
        try {
            for (isDark in listOf(false, true)) {
                javax.swing.UIManager.setLookAndFeel(
                    if (isDark) com.intellij.ide.ui.laf.darcula.DarculaLaf() else com.intellij.ide.ui.laf.IntelliJLaf(),
                )
                com.intellij.ui.JBColor.setDark(isDark)
                val e = openGrid("nullable.parquet")
                val root = e.component
                root.setSize(900, 300)
                layoutAll(root)
                val image = BufferedImage(900, 300, BufferedImage.TYPE_INT_ARGB)
                val g = image.createGraphics()
                try {
                    root.paint(g)
                } finally {
                    g.dispose()
                }
                val table = e.grid!!.table
                assertTrue("theme dark=$isDark", table.background != table.foreground)
                Disposer.dispose(e)
                editors.remove(e)
            }
        } finally {
            javax.swing.UIManager.setLookAndFeel(original)
            com.intellij.ui.JBColor.setDark(wasDark)
        }
    }

    fun `test real_header_mouse_click_sorts_the_model_column_after_columns_were_reordered`() {
        val e = openGrid("flat.parquet")
        val g = e.grid!!
        val t = g.table
        t.moveColumn(0, 4) // model column 0 (id) is now shown last
        val h = t.tableHeader
        val r = h.getHeaderRect(4)
        h.dispatchEvent(
            java.awt.event.MouseEvent(
                h, java.awt.event.MouseEvent.MOUSE_CLICKED, System.currentTimeMillis(), 0,
                r.centerX.toInt(), 5, 1, false, java.awt.event.MouseEvent.BUTTON1,
            ),
        )
        waitUntil("sorted") { g.sortState == SortState(0, false) }
        waitUntil("rows") {
            g.model.getValueAt(0, 0)
            g.model.isRowLoaded(0)
        }
        assertSame(AllIcons.General.ArrowUp, headerIconAtView(g, 4))
        for (v in 0..3) assertNull("view column $v", headerIconAtView(g, v))
    }

    fun `test sort_failure_reverts_indicator_keeps_order_and_shows_banner_with_retry`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        var flaky: Flaky? = null
        e.pageSourceFor = { Flaky(it).also { f -> flaky = f } }
        e.startOpen()
        waitUntil("grid") { e.grid != null }
        val g = e.grid!!
        val score = (0 until g.model.columnCount).first { g.model.getColumnName(it) == "score" }
        val original = column(g.model, "score")
        flaky!!.sortFailure = ViewerException(ErrorKind.IO, "sort boom")
        clickAndSettle(e, score)
        waitUntil("banner") { e.errorBanner?.label?.text?.contains("sort boom") == true }
        assertEquals(SortState(), g.sortState)
        assertNull(headerIcon(g, score))
        assertEquals(original, column(g.model, "score"))
        flaky.sortFailure = null
        e.errorBanner!!.actionButton!!.doClick()
        waitUntil("sorted after retry") { g.sortState == SortState(score, false) && e.errorBanner == null }
        assertSame(AllIcons.General.ArrowUp, headerIcon(g, score))
    }

    fun `test page_failure_shows_banner_and_retry_clears_it`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        var flaky: Flaky? = null
        e.pageSourceFor = {
            Flaky(it).also { f ->
                f.failPages = true
                flaky = f
            }
        }
        e.startOpen()
        waitUntil("grid") { e.grid != null }
        val m = e.grid!!.model
        waitUntil("banner") {
            m.getValueAt(0, 0)
            e.errorBanner?.label?.text?.contains("page boom") == true
        }
        flaky!!.failPages = false
        e.errorBanner!!.actionButton!!.doClick()
        waitUntil("banner cleared and page loaded") {
            m.getValueAt(0, 0)
            m.isRowLoaded(0) && e.errorBanner == null
        }
        assertNull(m.lastError.value)
    }

    fun `test cancelling_the_open_task_shows_cancelled_panel_and_retry_works`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { tracked(it) }, autoStart = false).also { editors += it }
        val reached = CountDownLatch(1)
        e.openCall = { _, _ ->
            reached.countDown()
            while (e.activeIndicator?.isCanceled != true) kotlinx.coroutines.delay(20)
            throw ViewerException(ErrorKind.CANCELLED, "cancelled by test")
        }
        offEdt { e.startOpen() }
        waitUntil("open running") { reached.count == 0L && e.activeIndicator != null }
        e.activeIndicator!!.cancel()
        waitUntil("cancelled panel") { e.errorPanel != null }
        assertEquals(ErrorKind.CANCELLED, e.errorPanel!!.kind)
        assertEquals("Loading was cancelled", e.errorPanel!!.message)
        e.openCall = { c, p -> c.open(p) }
        e.errorPanel!!.retryButton.doClick()
        waitUntil("grid after retry") { e.grid != null }
    }

    fun `test cancelled_load_all_targets_the_load_all_request_and_restores_the_link`() {
        val e = cappedEditor()
        val client = e.client!!
        val status = e.statusBar!!
        val reached = CountDownLatch(1)
        var loadAllId = 0
        e.loadAllCall = { c ->
            c.loadAll()
            loadAllId = c.lastLongRequestId
            c.page(0, 2) // page fetches (scrolling) change lastRequestId but must not redirect the cancel
            c.page(0, 3)
            reached.countDown()
            while (c.cancelTargets!!.isEmpty()) kotlinx.coroutines.delay(20)
            throw ViewerException(ErrorKind.CANCELLED, "cancelled by test")
        }
        e.activeIndicator = null
        offEdt { e.loadAll() }
        waitUntil("load all running") { reached.count == 0L && e.activeIndicator != null }
        assertTrue(client.lastRequestId != loadAllId)
        e.activeIndicator!!.cancel()
        waitUntil("link restored") { status.loadAllLink.isEnabled && client.cancelTargets!!.isNotEmpty() }
        assertEquals(listOf(loadAllId), client.cancelTargets!!.toList())
        assertTrue(status.summary(), status.summary().contains("2 rows loaded of 5"))
        // A second click works.
        e.loadAllCall = { it.loadAll() }
        status.loadAllLink.doClick()
        waitUntil("all rows") { e.statusBar?.summary()?.contains("5 rows") == true }
    }

    fun `test failed_load_all_shows_banner_restores_link_and_can_be_retried`() {
        for (failure in listOf<Exception>(ViewerException(ErrorKind.CORRUPT, "load boom"), IllegalStateException("load weird"))) {
            val e = cappedEditor()
            val status = e.statusBar!!
            e.loadAllCall = { throw failure }
            status.loadAllLink.doClick()
            waitUntil("banner for ${failure.message}") { e.errorBanner?.label?.text == failure.message }
            assertTrue(status.loadAllLink.isEnabled)
            assertTrue(status.summary(), status.summary().contains("2 rows loaded of 5"))
            e.loadAllCall = { it.loadAll() }
            status.loadAllLink.doClick()
            waitUntil("all rows") { e.statusBar?.summary()?.contains("5 rows") == true }
        }
    }

    fun `test non_viewer_exception_in_open_shows_io_error_panel`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        e.openCall = { _, _ -> throw IllegalStateException("kaboom") }
        e.startOpen()
        waitUntil("error panel") { e.errorPanel != null }
        assertEquals(ErrorKind.IO, e.errorPanel!!.kind)
        assertEquals("kaboom", e.errorPanel!!.message)
    }

    fun `test double_click_on_retry_starts_only_one_new_open`() {
        val created = java.util.concurrent.atomic.AtomicInteger()
        val e = BigDataEditor(project, projectFile("corrupt.parquet"), {
            created.incrementAndGet()
            SidecarClient(it)
        })
            .also { editors += it }
        waitUntil("error panel") { e.errorPanel != null }
        val first = e.errorPanel!!
        first.retryButton.doClick()
        first.retryButton.doClick() // the old button is disabled: ignored
        waitUntil("second error panel") { e.errorPanel != null && e.errorPanel !== first }
        assertEquals(2, created.get())
    }

    fun `test closing_the_editor_does_not_block_the_edt`() {
        val e = openGrid("flat.parquet")
        val start = System.nanoTime()
        Disposer.dispose(e)
        assertTrue("dispose took too long", TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - start) < 1000)
    }

    fun `test huge_cell_text_is_truncated_for_rendering_and_kept_in_the_tooltip`() {
        val table = com.intellij.ui.table.JBTable(javax.swing.table.DefaultTableModel(1, 1))
        val r = CellRenderer { true }
        val big = "x".repeat(10_000)
        val c = r.getTableCellRendererComponent(table, big, false, false, 0, 0) as JLabel
        assertEquals(MAX_CELL_CHARS + 1, c.text.length)
        assertTrue(c.text.endsWith("…"))
        assertEquals("<html>" + big.take(MAX_TOOLTIP_CHARS) + "</html>", c.toolTipText) // escaped HTML, see HtmlInjectionTest
        assertEquals("null", (r.getTableCellRendererComponent(table, null, false, false, 0, 0) as JLabel).text)
        assertEquals("…", (CellRenderer { false }.getTableCellRendererComponent(table, null, false, false, 0, 0) as JLabel).text)
    }

    // Simulates a theme change with UIManager defaults + JBColor.setDark and samples painted pixels of a null cell.
    fun `test cell_pixels_follow_the_theme_colors`() {
        val keys = listOf("Table.background", "Table.foreground", "Label.disabledForeground")
        val saved = keys.associateWith { javax.swing.UIManager.getColor(it) }
        val wasDark = !com.intellij.ui.JBColor.isBright()
        fun sample(dark: Boolean): Pair<Int, Int> {
            com.intellij.ui.JBColor.setDark(dark)
            javax.swing.UIManager.put("Table.background", if (dark) java.awt.Color(0x2B2B2B) else java.awt.Color.WHITE)
            javax.swing.UIManager.put("Table.foreground", if (dark) java.awt.Color(0xBBBBBB) else java.awt.Color.BLACK)
            javax.swing.UIManager.put("Label.disabledForeground", if (dark) java.awt.Color(0xFF8888) else java.awt.Color(0x880000))
            val table = com.intellij.ui.table.JBTable(javax.swing.table.DefaultTableModel(1, 1))
            val c = CellRenderer { true }.getTableCellRendererComponent(table, null, false, false, 0, 0)
            c.setSize(200, 24)
            val img = BufferedImage(200, 24, BufferedImage.TYPE_INT_ARGB)
            val g = img.createGraphics()
            try {
                c.paint(g)
            } finally {
                g.dispose()
            }
            val bg = img.getRGB(195, 12)
            val text = (0 until 200).flatMap { x -> (0 until 24).map { y -> img.getRGB(x, y) } }.first { it != bg }
            return bg to text
        }
        try {
            val light = sample(false)
            val dark = sample(true)
            assertTrue("background differs", light.first != dark.first)
            assertTrue("text differs", light.second != dark.second)
        } finally {
            saved.forEach { (k, v) -> javax.swing.UIManager.put(k, v) }
            com.intellij.ui.JBColor.setDark(wasDark)
        }
    }

    fun `test sort_failing_with_a_non_viewer_exception_shows_banner_and_later_sort_works`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        var flaky: Flaky? = null
        e.pageSourceFor = { Flaky(it).also { f -> flaky = f } }
        e.startOpen()
        waitUntil("grid") { e.grid != null }
        val g = e.grid!!
        flaky!!.sortFailure = IllegalStateException("sort weird")
        clickAndSettle(e, 0)
        waitUntil("banner") { e.errorBanner?.label?.text == "sort weird" }
        assertEquals(SortState(), g.sortState)
        flaky.sortFailure = null
        clickAndSettle(e, 0) // busy was reset: this sort runs
        waitUntil("sorted") { g.sortState == SortState(0, false) }
    }

    fun `test cancellation_exception_from_load_all_leaves_the_editor_usable`() {
        val e = cappedEditor()
        val status = e.statusBar!!
        e.loadAllCall = { throw com.intellij.openapi.progress.ProcessCanceledException() }
        status.loadAllLink.doClick()
        waitUntil("link restored") { status.loadAllLink.isEnabled && status.summary().contains("2 rows loaded of 5") }
        e.loadAllCall = { it.loadAll() }
        status.loadAllLink.doClick()
        waitUntil("all rows") { e.statusBar?.summary()?.contains("5 rows") == true }
    }

    fun `test cancel_relay_waits_for_a_long_request_id`() {
        val client = kotlinx.coroutines.runBlocking(kotlinx.coroutines.Dispatchers.IO) {
            tracked(Paths.get(System.getProperty("bdfv.sidecar.path")))
        }
        try {
            val indicator = com.intellij.openapi.progress.EmptyProgressIndicator().also { it.cancel() }
            val relay = CancelRelay(indicator, client)
            relay.poll()
            assertTrue(client.cancelTargets!!.isEmpty()) // no request yet: nothing to cancel (not cancel(0))
            kotlinx.coroutines.runBlocking(kotlinx.coroutines.Dispatchers.IO) { client.open(fixturePath("flat.parquet").toString()) }
            relay.poll()
            relay.poll()
            assertEquals(listOf(client.lastLongRequestId), client.cancelTargets!!.toList())
        } finally {
            client.dispose()
        }
    }

    fun `test copy_of_a_huge_cell_yields_the_full_text`() {
        val big = "y".repeat(10_000)
        val source = object : PageSource {
            override suspend fun page(offset: Int, limit: Int) = DecodedPage(listOf("a"), listOf(listOf<Any?>(big)))
            override suspend fun sort(column: String?, desc: Boolean) {}
            override suspend fun filter(filters: List<ColumnFilter>) = FilterResult(0, 0)
        }
        val scope = kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.IO)
        val model = PagedTableModel(source, OpenInfo("parquet", listOf(ColumnInfo("a", "Utf8")), 1, 1, false), scope)
        try {
            val g = GridView(model, {})
            waitUntil("page") {
                model.getValueAt(0, 0)
                model.isRowLoaded(0)
            }
            g.table.setRowSelectionInterval(0, 0)
            g.table.setColumnSelectionInterval(0, 0)
            val clipboard = Clipboard("test")
            g.table.transferHandler.exportToClipboard(g.table, clipboard, TransferHandler.COPY)
            assertEquals(big, (clipboard.getData(DataFlavor.stringFlavor) as String).trim())
        } finally {
            model.dispose()
            scope.cancel()
        }
    }

    private fun layoutAll(c: java.awt.Component) {
        if (c is Container) {
            c.doLayout()
            c.components.forEach { layoutAll(it) }
        }
    }

    fun `test filter_shows_match_count_and_banner_and_clear_all_restores_everything`() {
        val e = openGrid("flat.parquet")
        val m = e.grid!!.model
        assertNull(e.filterBanner)
        e.applyFilter(idAtLeast("3"))
        waitUntil("filtered") { m.rowCount == 3 && e.filterBanner != null }
        assertEquals("1 filter active", e.filterBanner!!.label.text)
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("3 of 5 loaded rows match"))
        assertEquals(listOf(3L, 4L, 5L), column(m, "id"))

        e.applyFilter(idAtLeast("3").with(3, ColumnFilter("", FilterOp.IS_TRUE)))
        waitUntil("two filters") { e.filterBanner?.label?.text == "2 filters active" }

        e.filterBanner!!.actionButton!!.doClick()
        waitUntil("cleared") { e.filterBanner == null && m.rowCount == 5 }
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("5 rows"))
        assertFalse(e.statusBar!!.summary().contains("match"))
    }

    fun `test a_filter_on_a_column_that_does_not_exist_is_ignored_and_does_not_leave_the_editor_busy`() {
        val e = openGrid("flat.parquet")
        val m = e.grid!!.model
        e.applyFilter(FilterState().with(99, ColumnFilter("", FilterOp.IS_NULL)))
        e.applyFilter(idAtLeast("3"))
        waitUntil("a later filter still applies") { m.rowCount == 3 && e.filterBanner != null }
    }

    fun `test failed_filter_reverts_to_the_previous_state_with_a_retry_banner`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        var flaky: Flaky? = null
        e.pageSourceFor = { Flaky(it).also { f -> flaky = f } }
        e.startOpen()
        waitUntil("grid") { e.grid != null }
        val m = e.grid!!.model
        e.applyFilter(idAtLeast("3"))
        waitUntil("first filter") { e.filterBanner != null && m.rowCount == 3 }

        flaky!!.filterFailure = ViewerException(ErrorKind.IO, "filter boom")
        e.applyFilter(idAtLeast("4"))
        waitUntil("error banner") { e.errorBanner?.label?.text == "filter boom" }
        assertEquals("1 filter active", e.filterBanner!!.label.text)
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("3 of 5 loaded rows match"))
        assertEquals(3, m.rowCount)

        flaky.filterFailure = null
        e.errorBanner!!.actionButton!!.doClick()
        waitUntil("retry applied") { m.rowCount == 2 && e.errorBanner == null }
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("2 of 5 loaded rows match"))
    }

    fun `test busy_flag_blocks_sort_and_filter_while_a_filter_runs`() {
        val e = BigDataEditor(project, projectFile("flat.parquet"), { SidecarClient(it) }, autoStart = false).also { editors += it }
        var flaky: Flaky? = null
        e.pageSourceFor = { Flaky(it).also { f -> flaky = f } }
        e.startOpen()
        waitUntil("grid") { e.grid != null }
        val m = e.grid!!.model
        val gate = kotlinx.coroutines.CompletableDeferred<Unit>()
        flaky!!.filterGate = gate
        e.activeIndicator = null
        offEdt { e.applyFilter(idAtLeast("3")) }
        waitUntil("filter running") { e.activeIndicator != null }
        e.onHeaderClick(0) // ignored: busy
        e.applyFilter(idAtLeast("5")) // ignored: busy
        gate.complete(Unit)
        waitUntil("filtered") { m.rowCount == 3 && e.filterBanner != null }
        assertEquals(0, flaky.sortCalls.get())
        assertEquals(SortState(), e.grid!!.sortState)
        // Not busy any more: sorting works again.
        clickAndSettle(e, 0)
        waitUntil("sorted") { e.grid!!.sortState == SortState(0, false) && flaky.sortCalls.get() == 1 }
    }

    fun `test load_all_keeps_the_filter_and_reload_drops_sort_and_filter`() {
        val e = cappedEditor()
        e.applyFilter(idAtLeast("2"))
        waitUntil("filtered") { e.grid!!.model.rowCount == 1 && e.filterBanner != null }
        assertTrue(e.statusBar!!.summary(), e.statusBar!!.summary().contains("1 of 2 loaded rows match"))
        waitUntil("notice") { e.statusBar!!.summary().contains("filtered over first 2 of 5 rows") }

        e.statusBar!!.loadAllLink.doClick()
        waitUntil("loaded all") { e.grid!!.model.rowCount == 4 && e.statusBar!!.summary().contains("4 of 5 loaded rows match") }
        assertEquals("1 filter active", e.filterBanner!!.label.text)
        assertFalse(e.statusBar!!.summary().contains("filtered over"))
    }

    fun `test reload_drops_sort_and_filters`() {
        val e = openGrid("flat.parquet")
        clickAndSettle(e, 0)
        e.applyFilter(idAtLeast("3"))
        waitUntil("filtered") { e.grid!!.model.rowCount == 3 }
        e.startOpen()
        waitUntil("reloaded") { e.grid != null && e.grid!!.model.rowCount == 5 && e.statusBar != null }
        assertNull(e.filterBanner)
        assertEquals(SortState(), e.grid!!.sortState)
        assertFalse(e.statusBar!!.summary().contains("match"))
    }
}
