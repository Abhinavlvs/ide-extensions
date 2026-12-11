package dev.idextensions.bigdatafileviewer

import com.intellij.notification.NotificationType
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.progress.EmptyProgressIndicator
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.awt.datatransfer.DataFlavor
import java.awt.datatransfer.StringSelection
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit

/** The Export Data dialog and the editor's export, against the real debug sidecar (and a fake one for replies it will not give on demand). */
class ExportDialogTest : BasePlatformTestCase() {
    private lateinit var dir: Path
    private val clients = mutableListOf<SidecarClient>()
    private val dialogs = mutableListOf<ExportDialog>()
    private val editors = mutableListOf<BigDataEditor>()
    private val fakes = mutableListOf<FakeSidecar>()

    override fun setUp() {
        super.setUp()
        dir = Files.createTempDirectory("bdfv-export-dialog-test")
    }

    override fun tearDown() {
        try {
            dialogs.forEach { Disposer.dispose(it.disposable) }
            editors.forEach { Disposer.dispose(it) }
            clients.forEach { it.dispose() }
            fakes.forEach { it.close() }
            dir.toFile().deleteRecursively()
        } finally {
            super.tearDown()
        }
    }

    private val binary: Path get() = Paths.get(System.getProperty("bdfv.sidecar.path"))

    private fun fixturePath(name: String): Path = Paths.get("..", "fixtures", name).toAbsolutePath().normalize()

    private fun copyFixture(name: String): Path = dir.resolve(name).also { Files.copy(fixturePath(name), it) }

    private fun <T> io(block: suspend () -> T): T = runBlocking(Dispatchers.IO) { withTimeout(30_000) { block() } }

    private fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (condition()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(5)
        }
    }

    private fun openedClient(path: Path, env: Map<String, String> = emptyMap()): Pair<SidecarClient, OpenInfo> {
        val c = runBlocking(Dispatchers.IO) { SidecarClient(binary, env) }.also { clients += it }
        return c to io { c.open(path.toString()) }
    }

    private fun dialog(
        client: SidecarClient,
        info: OpenInfo,
        source: Path,
        filtered: Boolean = false,
        hook: ((LoadResult?) -> Unit) -> Unit = { it(null) },
    ): ExportDialog = ExportDialog(project, client, info, source.toString(), filtered, false, hook).also { dialogs += it }

    private fun flatDialog(): ExportDialog {
        val src = copyFixture("flat.parquet")
        val (c, info) = openedClient(src)
        return dialog(c, info, src)
    }

    /** Waits for the preview of [d]'s current options and returns its text. */
    private fun previewOf(d: ExportDialog, expected: String): String {
        waitUntil("preview '${expected.take(30)}'") { d.previewArea.text == expected }
        return d.previewArea.text
    }

    private val flatCsv = "id,big,score,active,name\n1,10000000000,1.5,true,alpha\n2,20,-2.25,false,beta\n3,-30,0.0,true,gamma\n" +
        "4,40,10000000000.0,false,delta\n5,50,7.125,true,epsilon\n"
    private val flatJson = "[\n{\"id\":1,\"big\":10000000000,\"score\":1.5,\"active\":true,\"name\":\"alpha\"},\n" +
        "{\"id\":2,\"big\":20,\"score\":-2.25,\"active\":false,\"name\":\"beta\"},\n" +
        "{\"id\":3,\"big\":-30,\"score\":0.0,\"active\":true,\"name\":\"gamma\"},\n" +
        "{\"id\":4,\"big\":40,\"score\":10000000000.0,\"active\":false,\"name\":\"delta\"},\n" +
        "{\"id\":5,\"big\":50,\"score\":7.125,\"active\":true,\"name\":\"epsilon\"}\n]\n"
    private val sqlNote = "-- Standard SQL (ANSI quoting). For MySQL/MariaDB run with sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES.\n"
    private val insertHead = "INSERT INTO \"flat\" (\"id\", \"big\", \"score\", \"active\", \"name\") VALUES\n"
    private val flatSqlMulti = sqlNote + insertHead +
        "(1, 10000000000, 1.5, TRUE, 'alpha'),\n(2, 20, -2.25, FALSE, 'beta'),\n(3, -30, 0.0, TRUE, 'gamma'),\n" +
        "(4, 40, 10000000000.0, FALSE, 'delta'),\n(5, 50, 7.125, TRUE, 'epsilon');\n"
    private val flatSqlSingle = sqlNote +
        "$insertHead(1, 10000000000, 1.5, TRUE, 'alpha');\n$insertHead(2, 20, -2.25, FALSE, 'beta');\n" +
        "$insertHead(3, -30, 0.0, TRUE, 'gamma');\n$insertHead(4, 40, 10000000000.0, FALSE, 'delta');\n" +
        "$insertHead(5, 50, 7.125, TRUE, 'epsilon');\n"

    // ---- dialog ----------------------------------------------------------------------------------------------

    fun `test the dialog opens for every readable fixture and previews without an error`() {
        val names = listOf("flat", "nested", "nullable", "logical", "types").flatMap { listOf("$it.parquet", "$it.avro") } + "zstd.parquet"
        for (name in names) {
            val src = copyFixture(name)
            val (c, info) = openedClient(src)
            val d = dialog(c, info, src)
            assertEquals(name, ExportDialog.headingText(info, false), d.headingLabel.text)
            waitUntil("$name preview") { d.previewArea.text.isNotEmpty() || d.errorNote.isVisible }
            assertFalse("$name: ${d.errorNote.text}", d.errorNote.isVisible)
            assertEquals(Paths.get(src.toString().substringBeforeLast('.') + ".csv"), Paths.get(d.pathField.text))
        }
    }

    fun `test options are enabled per format and a format change moves the default file extension`() {
        val d = flatDialog()
        val csvOnly = listOf(d.transposeBox, d.headerBox, d.rowHeaderBox, d.neutraliseBox)
        assertTrue(csvOnly.all { it.isEnabled })
        assertTrue("formula neutralising is on by default", d.neutraliseBox.isSelected)
        assertFalse(d.tableField.isEnabled)
        assertFalse(d.rowsSpinner.isEnabled)
        assertFalse(d.sqlNote.isVisible)
        d.formatCombo.selectedItem = ExportFormat.JSON
        assertTrue(csvOnly.none { it.isEnabled })
        assertFalse(d.tableField.isEnabled)
        assertTrue(d.pathField.text, d.pathField.text.endsWith("flat.json"))
        d.formatCombo.selectedItem = ExportFormat.SQL_MULTI
        assertTrue(csvOnly.none { it.isEnabled })
        assertTrue(d.tableField.isEnabled && d.rowsSpinner.isEnabled)
        assertTrue(d.pathField.text, d.pathField.text.endsWith("flat.sql"))
        assertTrue("dialect note", d.sqlNote.isVisible && d.sqlNote.text.contains("ANSI_QUOTES,NO_BACKSLASH_ESCAPES"))
        d.formatCombo.selectedItem = ExportFormat.SQL_SINGLE
        assertTrue(d.tableField.isEnabled)
        assertFalse("rows per statement is for the multi-row form", d.rowsSpinner.isEnabled)
        d.pathField.text = "/somewhere/else.out" // typed by the user: a later format change keeps it
        d.formatCombo.selectedItem = ExportFormat.CSV
        assertEquals("/somewhere/else.out", d.pathField.text)
    }

    fun `test the preview equals the sidecar's export_text for each format and follows option changes`() {
        val d = flatDialog()
        assertEquals(flatCsv, previewOf(d, flatCsv))
        d.formatCombo.selectedItem = ExportFormat.JSON
        assertEquals(flatJson, previewOf(d, flatJson))
        d.formatCombo.selectedItem = ExportFormat.SQL_MULTI
        assertEquals(flatSqlMulti, previewOf(d, flatSqlMulti))
        d.formatCombo.selectedItem = ExportFormat.SQL_SINGLE
        assertEquals(flatSqlSingle, previewOf(d, flatSqlSingle))
        d.formatCombo.selectedItem = ExportFormat.CSV
        d.headerBox.doClick()
        assertEquals(flatCsv.substringAfter('\n'), previewOf(d, flatCsv.substringAfter('\n')))
        d.headerBox.doClick()
        d.rowHeaderBox.doClick()
        waitUntil("row header preview") { d.previewArea.text.startsWith(",id,big,score,active,name\n1,1,10000000000,") }
        d.rowHeaderBox.doClick()
        d.transposeBox.doClick()
        val transposed = "id,1,2,3,4,5\nbig,10000000000,20,-30,40,50\nscore,1.5,-2.25,0.0,10000000000.0,7.125\n" +
            "active,true,false,true,false,true\nname,alpha,beta,gamma,delta,epsilon\n"
        assertEquals(transposed, previewOf(d, transposed))
        // Whatever the controls say, the text equals what the sidecar returns for the same options.
        val direct =
            io { clients.last().exportText(d.format, d.currentOptions(), ExportDialog.PREVIEW_ROWS, ExportDialog.PREVIEW_MAX_BYTES) }
        assertEquals(direct.text, d.previewArea.text)
    }

    fun `test the rapid option changes show only the newest preview`() {
        val d = flatDialog()
        previewOf(d, flatCsv)
        d.formatCombo.selectedItem = ExportFormat.JSON
        d.formatCombo.selectedItem = ExportFormat.SQL_SINGLE
        d.formatCombo.selectedItem = ExportFormat.SQL_MULTI
        assertEquals(flatSqlMulti, previewOf(d, flatSqlMulti))
    }

    fun `test hostile text in the preview is escaped and never rendered as html`() {
        val hostile = "<html><img src=\"http://127.0.0.1:9/x\"><b>pwned</b>\n‮evil\u0000\r​end\n"
        FakeSidecar(1, listOf(FakeSidecar.textReply(1, hostile))).also { fakes += it }.let { fake ->
            val client = fake.client().also { clients += it }
            val d = ExportDialog(
                project,
                client,
                OpenInfo("parquet", listOf(ColumnInfo("<html>c", "Utf8")), 1, 1, false),
                "/x/<html>.parquet",
            )
                .also { dialogs += it }
            waitUntil("preview") { d.previewArea.text.isNotEmpty() }
            val shown = d.previewArea.text
            assertTrue(shown, shown.startsWith("<html><img"))
            assertFalse(shown, shown.contains('‮') || shown.contains('\u0000') || shown.contains('\r') || shown.contains('​'))
            assertTrue(shown, shown.contains("{U+202E}evil{U+0000}{U+000D}{U+200B}end"))
            // A plain text area, not an HTML capable component, and the labels draw plain text.
            for (label in listOf(d.headingLabel, d.previewLabel, d.copyStatus)) {
                assertEquals(true, label.getClientProperty("html.disable"))
            }
            assertFalse(d.pathField.text.isEmpty())
        }
    }

    fun `test a sql NUL error from the sidecar is shown readably in the dialog`() {
        val message = "column \"name\" row 3 holds a NUL character, which cannot be written safely as a SQL string literal"
        val fake = FakeSidecar(1, listOf(FakeSidecar.errorReply(1, "io", message))).also { fakes += it }
        val d = ExportDialog(
            project,
            fake.client().also {
                clients += it
            },
            OpenInfo("parquet", listOf(ColumnInfo("name", "Utf8")), 3, 3, false),
            "/x/f.parquet",
        )
            .also { dialogs += it }
        waitUntil("error shown") { d.errorNote.isVisible }
        assertEquals(message, d.errorNote.text)
        assertEquals("", d.previewArea.text)
    }

    // ---- copy ------------------------------------------------------------------------------------------------

    private fun clipboard(): String? = CopyPasteManager.getInstance().getContents<String>(DataFlavor.stringFlavor)

    fun `test copy puts the exact plain text on the clipboard`() {
        val d = flatDialog()
        previewOf(d, flatCsv)
        CopyPasteManager.getInstance().setContents(StringSelection("sentinel"))
        d.formatCombo.selectedItem = ExportFormat.SQL_MULTI
        d.copyToClipboard()
        waitUntil("copied") { d.copyStatus.text.startsWith("Copied") }
        assertEquals(flatSqlMulti, clipboard())
    }

    fun `test copy refuses text that was cut and stays disabled until an option changes`() {
        val d = flatDialog()
        previewOf(d, flatCsv)
        CopyPasteManager.getInstance().setContents(StringSelection("sentinel"))
        d.copyMaxBytes = 10 // the sidecar cuts the text: it would end mid-row
        d.copyToClipboard()
        waitUntil("notice") { d.copyStatus.text.startsWith("Too large") }
        assertEquals("nothing cut may reach the clipboard", "sentinel", clipboard())
        assertFalse(d.copyEnabled)
        assertTrue(d.copyStatus.text, d.copyStatus.text.contains("Export to File"))
        d.copyMaxBytes = null
        d.headerBox.doClick() // another text may fit
        assertTrue(d.copyEnabled)
        d.copyToClipboard()
        waitUntil("copied") { d.copyStatus.text.startsWith("Copied") }
        assertEquals(flatCsv.substringAfter('\n'), clipboard())
    }

    fun `test a copy reply that arrives after an option change is dropped`() {
        val d = flatDialog()
        previewOf(d, flatCsv)
        for (truncated in listOf(true, false)) {
            CopyPasteManager.getInstance().setContents(StringSelection("sentinel"))
            val gate = CompletableDeferred<Unit>()
            d.copyText = { _, _, _ ->
                gate.await()
                ExportText("stale text for the old options", truncated)
            }
            d.copyToClipboard()
            assertEquals("Copying...", d.copyStatus.text)
            assertFalse(d.copyEnabled)
            d.headerBox.doClick() // the options change while the copy runs
            gate.complete(Unit)
            waitUntil("copy finished") { d.copyEnabled }
            assertEquals("truncated=$truncated", "", d.copyStatus.text)
            assertEquals("truncated=$truncated", "sentinel", clipboard())
        }
        // A reply for the current options still applies.
        d.copyText = { _, _, _ -> ExportText("fresh", true) }
        d.copyToClipboard()
        waitUntil("notice") { d.copyStatus.text.startsWith("Too large") }
        assertFalse(d.copyEnabled)
    }

    // ---- capped files and Load all ----------------------------------------------------------------------------

    fun `test a capped file shows Load all, disables Export until the reply and recomputes the counts`() {
        val src = copyFixture("flat.parquet")
        val (c, info) = openedClient(src, mapOf("BDFV_CAP_ROWS" to "2"))
        assertTrue(info.capped)
        val pending = CopyOnWriteArrayList<(LoadResult?) -> Unit>()
        val d = dialog(c, info, src, hook = { done -> pending += done })
        assertEquals("Exporting 2 rows of 5 in the file", d.headingLabel.text)
        assertTrue(d.cappedNote.isVisible)
        assertTrue(d.loadAllLink.isVisible)
        assertTrue(d.exportEnabled)
        d.loadAllLink.doClick()
        assertEquals(1, pending.size)
        assertFalse("Export waits for the load_all reply", d.exportEnabled)
        assertFalse(d.copyEnabled)
        assertTrue(d.isLoadingAll)
        assertFalse("a request while loading is refused", d.tryExport())
        val reply = io { c.loadAll() }
        pending.single()(reply)
        assertFalse(d.isLoadingAll)
        assertTrue(d.exportEnabled)
        assertEquals("Exporting 5 rows of 5 in the file", d.headingLabel.text)
        assertFalse(d.loadAllLink.isVisible)
        assertEquals(flatCsv, previewOf(d, flatCsv))
    }

    fun `test the heading counts filtered rows and says when the budget stopped Load all`() {
        val info = OpenInfo("parquet", listOf(ColumnInfo("a", "Int64")), 20_000_000, 10_000_000, true, matched = 412)
        assertEquals("Exporting 412 rows (filtered) of 20,000,000 in the file", ExportDialog.headingText(info, true))
        assertEquals("Exporting 10,000,000 rows of 20,000,000 in the file", ExportDialog.headingText(info, false))
        assertEquals(
            "Exporting 1 row (filtered) of 2,000,000+ in the file",
            ExportDialog.headingText(info.copy(rows = null, matched = 1, loaded = 2_000_000), true),
        )
        val src = copyFixture("flat.parquet")
        val (c, i) = openedClient(src, mapOf("BDFV_CAP_ROWS" to "2"))
        val d = dialog(c, i, src, hook = { done -> done(LoadResult(2, true, 2)) })
        d.loadAllLink.doClick()
        assertTrue(d.cappedNote.text, d.cappedNote.text.contains("Load all reached its limit"))
        assertFalse(d.loadAllLink.isVisible)
    }

    // ---- Export to File ---------------------------------------------------------------------------------------

    fun `test overwrite is asked before replacing a file and passed to the sidecar`() {
        val d = flatDialog()
        val target = dir.resolve("existing.csv").also { Files.writeString(it, "old") }
        d.pathField.text = target.toString()
        d.confirmOverwrite = { false }
        assertFalse(d.tryExport())
        assertNull(d.request)
        d.confirmOverwrite = { it == target.toString() }
        assertTrue(d.tryExport())
        assertEquals(ExportRequest(ExportFormat.CSV, d.currentOptions(), target.toString(), overwrite = true), d.request)
        d.pathField.text = dir.resolve("new.csv").toString()
        d.confirmOverwrite = {
            fail("a new file needs no confirmation")
            false
        }
        assertTrue(d.tryExport())
        assertFalse(d.request!!.overwrite)
        d.pathField.text = dir.toString()
        assertFalse("a folder is not a file", d.tryExport())
    }

    fun `test a relative output path is refused in the dialog and the options are kept`() {
        val d = flatDialog()
        d.formatCombo.selectedItem = ExportFormat.JSON
        d.headerBox.isSelected = false
        val options = d.currentOptions()
        for (relative in listOf("out.csv", "sub/out.csv", "./out.csv", "../out.csv")) {
            d.pathField.text = relative
            d.confirmOverwrite = {
                fail("a relative path is never checked against the IDE's folder")
                false
            }
            assertFalse(relative, d.tryExport())
            assertNull(relative, d.request)
            assertTrue(d.errorNote.isVisible)
            assertEquals(ExportDialog.RELATIVE_PATH_NOTE, d.errorNote.text)
            assertEquals(ExportFormat.JSON, d.format)
            assertEquals(options, d.currentOptions())
            assertEquals(relative, d.pathField.text)
        }
        val target = dir.resolve("out.json")
        d.pathField.text = target.toString()
        assertTrue(d.tryExport())
        assertEquals(ExportRequest(ExportFormat.JSON, options, target.toString(), overwrite = false), d.request)
    }

    private fun editorOn(name: String, env: Map<String, String> = emptyMap()): BigDataEditor {
        val target = copyFixture(name)
        val file: VirtualFile = LocalFileSystem.getInstance().refreshAndFindFileByNioFile(target)!!
        val e = BigDataEditor(project, file, { SidecarClient(it, env) }).also { editors += it }
        waitUntil("grid") { e.grid != null }
        val m = e.grid!!.model
        waitUntil("first page") {
            m.getValueAt(0, 0)
            m.isRowLoaded(0)
        }
        return e
    }

    private class Notices(editor: BigDataEditor) {
        val list = CopyOnWriteArrayList<Pair<NotificationType, String>>()

        init {
            editor.exportNotifier = { t, text -> list += t to text }
        }
    }

    private fun exportViaEditor(e: BigDataEditor, notices: Notices, request: ExportRequest): Pair<NotificationType, String> {
        val before = notices.list.size
        // A background task blocks its caller in unit-test mode, so start it off the EDT.
        ApplicationManager.getApplication().executeOnPooledThread { e.startExport(request) }
        waitUntil("export outcome") { notices.list.size > before }
        waitUntil("editor idle") { !e.isBusy }
        return notices.list.last()
    }

    fun `test Export to File writes the exact bytes for every format and reports the row count`() {
        val e = editorOn("flat.parquet")
        val notices = Notices(e)
        val expected = mapOf(
            ExportFormat.CSV to flatCsv,
            ExportFormat.JSON to flatJson,
            ExportFormat.SQL_MULTI to flatSqlMulti,
            ExportFormat.SQL_SINGLE to flatSqlSingle,
        )
        for ((format, text) in expected) {
            val d = dialog(e.client!!, OpenInfo("parquet", emptyList(), 5, 5, false), dir.resolve("flat.parquet"))
            d.formatCombo.selectedItem = format
            val target = dir.resolve("out-${format.wire}")
            d.pathField.text = target.toString()
            assertTrue(d.tryExport())
            val (type, message) = exportViaEditor(e, notices, d.request!!)
            assertEquals(message, NotificationType.INFORMATION, type)
            assertEquals("Exported 5 rows to $target", message)
            assertEquals(format.wire, text, Files.readString(target))
        }
        assertEquals(
            emptyList<String>(),
            Files.list(dir).use { s ->
                s.map { it.fileName.toString() }.filter { it.startsWith(".bdfv-export-") }.toList()
            },
        )
        assertNotNull("the VFS knows the written file", LocalFileSystem.getInstance().findFileByNioFile(dir.resolve("out-csv")))
    }

    fun `test the filtered and sorted view is what gets exported`() {
        val e = editorOn("flat.parquet")
        val notices = Notices(e)
        e.applyFilter(FilterState().with(0, ColumnFilter("", FilterOp.GT, "2")))
        waitUntil("filtered") { e.grid!!.model.matchedRows == 3L && e.grid!!.filterState.active }
        e.onHeaderClick(4)
        e.onHeaderClick(4)
        waitUntil("sorted desc") { e.grid!!.sortState == SortState(4, true) }
        // The dialog the editor opens counts the matches.
        var shown: ExportDialog? = null
        e.showExportDialog = {
            shown = it
            false
        }
        e.openExportDialog()
        assertEquals("Exporting 3 rows (filtered) of 5 in the file", shown!!.headingLabel.text)
        Disposer.dispose(shown!!.disposable)
        val target = dir.resolve("view.csv")
        val (type, message) = exportViaEditor(e, notices, ExportRequest(ExportFormat.CSV, ExportOptions(), target.toString(), false))
        assertEquals(message, NotificationType.INFORMATION, type)
        assertEquals(
            "id,big,score,active,name\n3,-30,0.0,true,gamma\n5,50,7.125,true,epsilon\n4,40,10000000000.0,false,delta\n",
            Files.readString(target),
        )
    }

    fun `test exporting onto the open file is refused with a readable error and the file is untouched`() {
        val e = editorOn("flat.parquet")
        val notices = Notices(e)
        val source = dir.resolve("flat.parquet")
        val before = Files.readAllBytes(source)
        val d = dialog(e.client!!, OpenInfo("parquet", emptyList(), 5, 5, false), source)
        d.pathField.text = source.toString()
        d.confirmOverwrite = { true }
        assertTrue(d.tryExport())
        val (type, message) = exportViaEditor(e, notices, d.request!!)
        assertEquals(message, NotificationType.ERROR, type)
        assertTrue(message, message.startsWith("Export failed: "))
        assertTrue(Files.readAllBytes(source).contentEquals(before))
        assertNull("the editor stays on the grid", e.errorPanel)
    }

    fun `test the export dialog opens from the status bar link and the grid popup menu`() {
        val e = editorOn("flat.parquet")
        val shown = mutableListOf<ExportDialog>()
        e.showExportDialog = {
            shown += it
            false
        }
        assertTrue(e.statusBar!!.summary().contains("Export..."))
        e.statusBar!!.onExport()
        e.grid!!.exportMenuItem.doClick()
        assertEquals(2, shown.size)
        assertEquals("Export Data...", e.grid!!.exportMenuItem.text)
        shown.forEach { Disposer.dispose(it.disposable) }
    }

    // ---- cancel and temp files ---------------------------------------------------------------------------------

    fun `test cancelling an export sends cancel and the cancelled reply leaves no file`() {
        // The fake reads the export (line 1) and then the cancel (line 2) and answers the export with `cancelled`.
        val fake = FakeSidecar(2, listOf(FakeSidecar.errorReply(1, "cancelled", "cancelled"))).also { fakes += it }
        val client = fake.client().also { clients += it }
        client.cancelTargets = CopyOnWriteArrayList()
        val indicator = EmptyProgressIndicator().apply { cancel() }
        val target = dir.resolve("never.csv")
        val outcome = runExportToFile(indicator, client, ExportRequest(ExportFormat.CSV, ExportOptions(), target.toString(), false))
        assertEquals(ErrorKind.CANCELLED, (outcome.result.exceptionOrNull() as ViewerException).kind)
        assertFalse(outcome.processGone)
        assertEquals(listOf(client.lastLongRequestId), client.cancelTargets!!.toList())
        assertFalse(Files.exists(target))
    }

    fun `test a sidecar that dies during an export has only its own exact temp file removed`() {
        val target = dir.resolve("out.csv")
        val ours = ".bdfv-export-\$\$-1.tmp"
        val fake = FakeSidecar(
            1,
            emptyList(),
            "d='$dir'\ntouch \"\$d/$ours\" \"\$d/.bdfv-export-999999-1.tmp\" \"\$d/.bdfv-export-\$\$-2.tmp\" \"\$d/keep.txt\" \"\$d/out.csv.bak\"\nexit 3",
        ).also { fakes += it }
        val client = fake.client().also { clients += it }
        val outcome =
            runExportToFile(EmptyProgressIndicator(), client, ExportRequest(ExportFormat.CSV, ExportOptions(), target.toString(), false))
        assertTrue(outcome.result.isFailure)
        assertTrue("process gone", outcome.processGone)
        val left = Files.list(dir).use { s -> s.map { it.fileName.toString() }.toList() }.sorted()
        val pid = client.process.pid()
        assertFalse(".bdfv-export-$pid-1.tmp" in left)
        assertTrue(
            left.toString(),
            left.containsAll(listOf(".bdfv-export-999999-1.tmp", ".bdfv-export-$pid-2.tmp", "keep.txt", "out.csv.bak")),
        )
    }

    fun `test the temp cleanup touches only the exact regular file of its pid and request`() {
        val target = dir.resolve("t.csv")
        val exact = dir.resolve(".bdfv-export-42-7.tmp").also { Files.writeString(it, "x") }
        val others = listOf(".bdfv-export-42-8.tmp", ".bdfv-export-43-7.tmp", ".bdfv-export-42-7.tmp.bak", "t.csv").map {
            dir.resolve(it).also { p -> Files.writeString(p, "x") }
        }
        assertTrue(cleanupExportTemp(target, 42, 7))
        assertFalse(Files.exists(exact))
        assertTrue(others.all { Files.exists(it) })
        assertFalse("already gone", cleanupExportTemp(target, 42, 7))
        // A symlink of that name is not followed and not deleted; a directory neither.
        val secret = dir.resolve("secret.txt").also { Files.writeString(it, "keep") }
        val link = dir.resolve(".bdfv-export-42-9.tmp")
        Files.createSymbolicLink(link, secret)
        assertFalse(cleanupExportTemp(target, 42, 9))
        assertTrue(Files.isSymbolicLink(link) && Files.exists(secret))
        val folder = Files.createDirectory(dir.resolve(".bdfv-export-42-10.tmp"))
        assertFalse(cleanupExportTemp(target, 42, 10))
        assertTrue(Files.isDirectory(folder))
    }
}
