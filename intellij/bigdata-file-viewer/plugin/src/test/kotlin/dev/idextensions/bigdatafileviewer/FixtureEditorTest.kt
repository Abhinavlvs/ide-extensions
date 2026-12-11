package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.fileEditor.FileEditorManager
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.testFramework.FileEditorManagerTestCase
import com.intellij.testFramework.PlatformTestUtil
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.awt.Container
import java.awt.image.BufferedImage
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit
import javax.swing.JButton

/**
 * Opens every committed fixture the way a user does: through [FileEditorManager] in the light test project, so the
 * real provider, the real editor and the real debug sidecar are involved. Expected values come from a second,
 * independent [SidecarClient] on the same file, so the grid is checked against what the sidecar serves, not against
 * constants. Fixtures are copied to a real temp directory because the sidecar cannot read the light fixture's
 * in-memory file system. Waiting pumps the EDT until a condition holds (30 s deadline).
 */
class FixtureEditorTest : FileEditorManagerTestCase() {
    private lateinit var dir: Path
    private val clients = mutableListOf<SidecarClient>()

    private val readable = listOf("flat", "nested", "nullable", "logical", "types").flatMap { listOf("$it.parquet", "$it.avro") } +
        "zstd.parquet"
    private val failing = mapOf(
        "corrupt.parquet" to ErrorKind.CORRUPT,
        "unsupported_codec.parquet" to ErrorKind.UNSUPPORTED_CODEC,
        "empty.parquet" to ErrorKind.EMPTY,
        "empty.avro" to ErrorKind.EMPTY,
    )

    override fun setUp() {
        super.setUp()
        dir = Files.createTempDirectory("bdfv-fixture-editor")
        // FileEditorManagerTestCase installs the real FileEditorManagerImpl (the light fixture's stub opens text editors only),
        // so the provider, tab handling and disposal on close are the production code paths.
    }

    override fun tearDown() {
        try {
            FileEditorManager.getInstance(project).openFiles.forEach { FileEditorManager.getInstance(project).closeFile(it) }
            clients.forEach { it.dispose() }
            dir.toFile().deleteRecursively()
        } finally {
            super.tearDown()
        }
    }

    private fun projectFile(name: String): VirtualFile {
        val target = dir.resolve(name)
        Files.copy(
            Paths.get("..", "fixtures", name).toAbsolutePath().normalize(),
            target,
            java.nio.file.StandardCopyOption.REPLACE_EXISTING,
        )
        return LocalFileSystem.getInstance().refreshAndFindFileByNioFile(target)!!
    }

    private fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (condition()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(5)
        }
    }

    private fun openInManager(file: VirtualFile): BigDataEditor {
        FileEditorManager.getInstance(project).openFile(file, false)
        return FileEditorManager.getInstance(project).getEditors(file).filterIsInstance<BigDataEditor>().single()
    }

    /** What a second client sees in [file]: the open reply and all rows. */
    private fun expected(file: VirtualFile): Pair<OpenInfo, List<List<Any?>>> {
        val c = runBlocking(Dispatchers.IO) { SidecarClient(Paths.get(System.getProperty("bdfv.sidecar.path"))) }.also { clients += it }
        return runBlocking(Dispatchers.IO) {
            withTimeout(60_000) {
                val info = c.open(file.path)
                val rows = mutableListOf<List<Any?>>()
                while (rows.size < info.loaded) rows.addAll(c.page(rows.size, PagedTableModel.PAGE_SIZE).rows)
                info to rows
            }
        }.also { c.dispose() }
    }

    private fun gridOf(e: BigDataEditor, name: String): GridView {
        waitUntil("grid for $name") { e.grid != null }
        val m = e.grid!!.model
        waitUntil("first page of $name") {
            m.getValueAt(0, 0)
            m.isRowLoaded(0)
        }
        return e.grid!!
    }

    private fun modelRows(m: PagedTableModel): List<List<Any?>> {
        waitUntil("all rows") {
            (0 until m.rowCount).forEach { m.getValueAt(it, 0) }
            (0 until m.rowCount).all { m.isRowLoaded(it) }
        }
        return (0 until m.rowCount).map { r -> (0 until m.columnCount).map { m.getValueAt(r, it) } }
    }

    private fun clickAndSettle(e: BigDataEditor, column: Int) {
        e.onHeaderClick(column)
        val m = e.grid!!.model
        waitUntil("sort settled") {
            m.getValueAt(0, 0)
            m.isRowLoaded(0)
        }
    }

    fun `test every_readable_fixture_opens_with_matching_grid_status_bar_and_sort_cycle`() {
        for (name in readable) {
            val file = projectFile(name)
            val (info, rows) = expected(file)
            val e = openInManager(file)
            val g = gridOf(e, name)
            val m = g.model
            assertEquals(name, info.columns.map { it.name }, (0 until m.columnCount).map { m.getColumnName(it) })
            assertEquals("$name rows", rows, modelRows(m))
            val status = e.statusBar!!.summary()
            for (part in listOf(
                StatusBarPanel.rowsText(info),
                if (info.columns.size ==
                    1
                ) {
                    "1 column"
                } else {
                    "${info.columns.size} columns"
                },
                StatusBarPanel.formatName(info.format),
            )) {
                assertTrue("$name status bar '$status' lacks '$part'", status.contains(part))
            }
            assertNull("$name must open without a banner", e.errorBanner)
            // Header click cycles ascending, descending, off on the first column; off restores file order.
            for ((step, expectedState) in listOf(SortState(0, false), SortState(0, true), SortState()).withIndex()) {
                clickAndSettle(e, 0)
                waitUntil("$name step $step state") { g.sortState == expectedState }
                waitUntil("$name step $step rows") {
                    m.getValueAt(0, 0)
                    m.isRowLoaded(0)
                }
                val now = modelRows(m)
                assertEquals("$name step $step: still the same rows", rows.sortedBy { it.toString() }, now.sortedBy { it.toString() })
                if (expectedState.column == null) assertEquals("$name: off restores file order", rows, now)
            }
            FileEditorManager.getInstance(project).closeFile(file)
        }
    }

    fun `test a_filter_through_the_popup_shows_fewer_rows_and_the_match_status`() {
        val file = projectFile("flat.parquet")
        val (info, rows) = expected(file)
        val e = openInManager(file)
        val g = gridOf(e, "flat.parquet")
        val popups = mutableListOf<FilterPopup>()
        e.showFilterPopup = { p, _ -> popups += p }
        // The first column's first value: equals is valid for text and ordered columns alike.
        val wanted = rows[0][0].toString()
        val matching = rows.count { it[0].toString() == wanted }
        assertTrue("the fixture needs a column that a value narrows down", matching < rows.size)
        e.onFilterClick(0, java.awt.Rectangle(0, 0, 100, 24))
        val p = popups.single()
        p.operatorCombo.selectedItem = FilterOp.EQUALS
        p.valueField.text = wanted
        p.apply()
        waitUntil("filtered rows") {
            g.model.getValueAt(0, 0)
            g.model.rowCount == matching && g.model.isRowLoaded(0)
        }
        assertEquals(FilterState().with(0, ColumnFilter("", FilterOp.EQUALS, wanted)), g.filterState)
        waitUntil("match status") { e.statusBar!!.summary().contains("$matching of ${info.loaded} loaded rows match") }
        assertEquals("1 filter active", e.filterBanner!!.label.text)
        // Clear removes it again.
        popups.clear()
        e.onFilterClick(0, java.awt.Rectangle(0, 0, 100, 24))
        popups.single().clear()
        waitUntil("unfiltered rows") { g.model.rowCount == rows.size }
        assertFalse(g.filterState.active)
    }

    fun `test every_failing_fixture_shows_its_error_panel_and_retry_reopens`() {
        for ((name, kind) in failing) {
            val e = openInManager(projectFile(name))
            waitUntil("$name error panel") { e.errorPanel != null }
            val first = e.errorPanel!!
            assertEquals(name, kind, first.kind)
            assertNull("$name: no grid", e.grid)
            assertTrue("$name: Retry is enabled", first.retryButton.isEnabled)
            assertEquals(name, ErrorPanel.titleFor(kind), first.titleLabel.text)
            val oldClient = e.client
            first.retryButton.doClick()
            assertFalse("a click disables Retry so a double click cannot reopen twice", first.retryButton.isEnabled)
            waitUntil("$name error panel after Retry") { e.errorPanel != null && e.errorPanel !== first }
            assertEquals("$name after Retry", kind, e.errorPanel!!.kind)
            assertTrue("$name after Retry: a fresh enabled Retry", e.errorPanel!!.retryButton.isEnabled)
            assertTrue("$name: the failed session's process is gone", oldClient == null || !oldClient.process.isAlive)
        }
    }

    // IntelliJLaf() is deprecated, but its replacement (LafManager themes) installs the whole IDE theme; this test only needs the
    // light look and feel instance to paint.
    @Suppress("DEPRECATION")
    fun `test every_readable_fixture_paints_in_light_and_dark_themes`() {
        val original = javax.swing.UIManager.getLookAndFeel()
        val wasDark = !com.intellij.ui.JBColor.isBright()
        try {
            for (isDark in listOf(false, true)) {
                javax.swing.UIManager.setLookAndFeel(
                    if (isDark) com.intellij.ide.ui.laf.darcula.DarculaLaf() else com.intellij.ide.ui.laf.IntelliJLaf(),
                )
                com.intellij.ui.JBColor.setDark(isDark)
                for (name in readable) {
                    val file = projectFile(name)
                    val e = openInManager(file)
                    gridOf(e, name)
                    val root = e.component
                    root.setSize(1200, 300)
                    layoutAll(root)
                    val image = BufferedImage(1200, 300, BufferedImage.TYPE_INT_ARGB)
                    val g = image.createGraphics()
                    try {
                        root.paint(g) // any exception in a renderer fails the test
                    } finally {
                        g.dispose()
                    }
                    FileEditorManager.getInstance(project).closeFile(file)
                }
            }
        } finally {
            javax.swing.UIManager.setLookAndFeel(original)
            com.intellij.ui.JBColor.setDark(wasDark)
        }
    }

    private fun layoutAll(c: java.awt.Component) {
        if (c is Container) {
            c.doLayout()
            c.components.forEach { layoutAll(it) }
        }
    }

    fun `test closing_the_tab_disposes_the_client_and_kills_the_process`() {
        val file = projectFile("flat.parquet")
        val e = openInManager(file)
        gridOf(e, "flat.parquet")
        val client = e.client!!
        assertTrue(client.process.isAlive)
        FileEditorManager.getInstance(project).closeFile(file)
        waitUntil("process exit after closing the tab") { !client.process.isAlive }
        assertEquals("the editor manager no longer holds the file", 0, FileEditorManager.getInstance(project).getEditors(file).size)
    }

    fun `test opening_the_same_file_twice_reuses_the_editor_and_one_sidecar`() {
        val file = projectFile("types.parquet")
        val before = sidecarProcesses()
        val first = openInManager(file)
        gridOf(first, "types.parquet")
        val second = openInManager(file)
        assertSame("a second open focuses the existing tab", first, second)
        assertSame("one sidecar for one editor", first.client, second.client)
        // Processes of earlier tests may still be exiting, which only lowers the count: at most one new sidecar.
        waitUntil("at most one new sidecar process") { sidecarProcesses() <= before + 1 }
        assertTrue(first.client!!.process.isAlive)
        assertEquals(1, FileEditorManager.getInstance(project).openFiles.count { it == file })
    }

    fun `test two_editors_over_one_file_get_one_sidecar_each_and_are_independent`() {
        // Two editors over one file (for example a split) are independent: closing one leaves the other working.
        val file = projectFile("flat.avro")
        val a = BigDataEditor(project, file)
        val b = BigDataEditor(project, file)
        try {
            val ga = gridOf(a, "a")
            val gb = gridOf(b, "b")
            assertNotSame(a.client, b.client)
            assertEquals(modelRows(ga.model), modelRows(gb.model))
            val ca = a.client!!
            com.intellij.openapi.util.Disposer.dispose(a)
            waitUntil("a's process exits") { !ca.process.isAlive }
            assertTrue("b is unaffected", b.client!!.process.isAlive)
            clickAndSettle(b, 0)
            assertEquals(SortState(0, false), gb.sortState)
        } finally {
            com.intellij.openapi.util.Disposer.dispose(a)
            com.intellij.openapi.util.Disposer.dispose(b)
        }
    }

    fun `test a_uint64_value_above_long_max_shows_in_the_grid_not_an_error`() {
        val src = Paths.get("src", "test", "resources", "u64-above-i64-max.parquet").toAbsolutePath()
        val target = dir.resolve("u64.parquet")
        Files.copy(src, target)
        val file = LocalFileSystem.getInstance().refreshAndFindFileByNioFile(target)!!
        val e = openInManager(file)
        val g = gridOf(e, "u64")
        assertNull("no error banner", e.errorBanner)
        assertEquals("18446744073709551615", g.model.getValueAt(1, 1).toString())
        assertNull(g.model.getValueAt(2, 1))
    }

    private fun sidecarProcesses(): Int = ProcessHandle.current().children().filter { h ->
        h.info().command().map { it.endsWith("bdfv-sidecar") }.orElse(false)
    }.count().toInt()
}
