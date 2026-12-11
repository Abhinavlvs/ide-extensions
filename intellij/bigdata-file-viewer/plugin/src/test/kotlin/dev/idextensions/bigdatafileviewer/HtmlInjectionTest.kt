package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import java.awt.Dimension
import java.awt.event.MouseEvent
import java.awt.image.BufferedImage
import java.net.ServerSocket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import javax.swing.JLabel
import javax.swing.JToolTip
import javax.swing.plaf.basic.BasicHTML

/** A localhost server that records the request line of every connection. Used as a "did the UI fetch my URL" sensor. */
private class Sensor : AutoCloseable {
    private val server = ServerSocket(0, 50, java.net.InetAddress.getLoopbackAddress())
    val port: Int get() = server.localPort
    val paths = CopyOnWriteArrayList<String>()

    init {
        Thread {
            try {
                while (true) {
                    val s = server.accept()
                    try {
                        val line = s.getInputStream().bufferedReader().readLine() ?: ""
                        paths += line.split(' ').getOrElse(1) { "?" }
                        s.getOutputStream().write("HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n".toByteArray())
                    } finally {
                        s.close()
                    }
                }
            } catch (_: java.io.IOException) {
            }
        }.apply {
            isDaemon = true
            name = "html-sensor"
        }.start()
    }

    fun url(name: String) = "http://127.0.0.1:$port/$name"

    override fun close() = server.close()
}

/**
 * H-1 / L-6: text from a data file must never be rendered as HTML (a `<html><img src=...>` cell, column name or tooltip
 * would make the IDE fetch the URL) and bidi/control characters must be visible.
 */
private fun cp(code: Int) = String(Character.toChars(code))

class HtmlInjectionTest : BasePlatformTestCase() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val sensor = Sensor()
    private val disposables = mutableListOf<PagedTableModel>()

    override fun tearDown() {
        try {
            disposables.forEach { it.dispose() }
            scope.cancel()
            sensor.close()
        } finally {
            super.tearDown()
        }
    }

    private fun evil(name: String) = """<html><img src="${sensor.url(name)}"><b>pwned</b>"""

    private fun gridWith(columnName: String, cell: String, onSort: (Int) -> Unit = {}): GridView {
        val source = object : PageSource {
            override suspend fun page(offset: Int, limit: Int) =
                DecodedPage(listOf(columnName), (offset until offset + limit).map { listOf<Any?>(cell) })
            override suspend fun sort(column: String?, desc: Boolean) {}
            override suspend fun filter(filters: List<ColumnFilter>) = FilterResult(0, 0)
        }
        val info = OpenInfo("parquet", listOf(ColumnInfo(columnName, "Utf8")), 10, 10, false)
        val model = PagedTableModel(source, info, scope).also { disposables += it }
        val grid = GridView(model, onSort)
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (model.getValueAt(0, 0) == null) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            check(System.nanoTime() < deadline) { "page did not load" }
            Thread.onSpinWait()
        }
        PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
        return grid
    }

    private fun paint(c: java.awt.Component, w: Int = 600, h: Int = 200) {
        c.size = Dimension(w, h)
        if (c is java.awt.Container) c.doLayout()
        val img = BufferedImage(w, h, BufferedImage.TYPE_INT_ARGB)
        val g = img.createGraphics()
        try {
            c.paint(g)
        } finally {
            g.dispose()
        }
    }

    /** Paints a label that is NOT protected and waits until the sensor saw it: proves the sensor and the HTML path work here. */
    private fun waitForControlHit() {
        val control = JLabel(evil("control"))
        assertNotNull("control label must have an HTML view", control.getClientProperty(BasicHTML.propertyKey))
        paint(control, 300, 40)
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while ("/control" !in sensor.paths) {
            check(System.nanoTime() < deadline) { "control label did not reach the sensor: the test cannot show anything" }
            Thread.sleep(20)
        }
        Thread.sleep(300) // grace for the other requests that were started before the control one
    }

    fun `test cell header and tooltip html never reach the network`() {
        val grid = gridWith(evil("header"), evil("cell") + " ".repeat(400))
        val table = grid.table
        table.columnModel.getColumn(0).width = 80
        paint(table.tableHeader, 600, 40)
        paint(table, 600, 100)

        val cell = table.getCellRenderer(0, 0).getTableCellRendererComponent(table, table.getValueAt(0, 0), false, false, 0, 0)
        val header = table.tableHeader.defaultRenderer.getTableCellRendererComponent(table, table.getColumnName(0), false, false, -1, 0)
        assertEquals(true, (cell as javax.swing.JComponent).getClientProperty("html.disable"))
        assertEquals(true, (header as javax.swing.JComponent).getClientProperty("html.disable"))
        assertNull("cell text must not get an HTML view", cell.getClientProperty(BasicHTML.propertyKey))
        assertNull("header text must not get an HTML view", header.getClientProperty(BasicHTML.propertyKey))

        // The tooltip the table shows for the cell, painted the way Swing paints it.
        val rect = table.getCellRect(0, 0, true)
        val tip = table.getToolTipText(MouseEvent(table, MouseEvent.MOUSE_MOVED, 0, 0, rect.x + 5, rect.y + 5, 0, false))
        assertNotNull("a cut cell has a tooltip", tip)
        val toolTip: JToolTip = table.createToolTip()
        toolTip.tipText = tip
        paint(toolTip, 500, 100)

        waitForControlHit()
        assertEquals("the viewer must not have fetched any file-derived URL", listOf("/control"), sensor.paths.toList())
    }

    fun `test header funnel and filter popup never render file text as html`() {
        val grid = gridWith(evil("header"), "x")
        grid.filterState = FilterState().with(0, ColumnFilter("", FilterOp.CONTAINS, evil("value")))
        paint(grid.table.tableHeader, 600, 40)
        val popup = FilterPopup(ColumnInfo(evil("popup-column"), "Utf8"), ColumnFilter("", FilterOp.CONTAINS, evil("popup-value"))) {}
        paint(popup.content, 600, 200)
        val label = popup.content.components.filterIsInstance<javax.swing.JLabel>().first()
        assertEquals(true, label.getClientProperty("html.disable"))
        assertNull("popup title must not get an HTML view", label.getClientProperty(BasicHTML.propertyKey))
        assertNull("filter value must not get an HTML view", popup.valueField.getClientProperty(BasicHTML.propertyKey))
        waitForControlHit()
        assertEquals(listOf("/control"), sensor.paths.toList())
    }

    fun `test tooltip is escaped html and carries no markup from the data`() {
        val tip = tooltipHtml("a<b>&c\nd<html><img src=http://x/>")
        assertEquals("<html>a&lt;b&gt;&amp;c<br>d&lt;html&gt;&lt;img src=http://x/&gt;</html>", tip)
        assertFalse(tip.removePrefix("<html>").removeSuffix("</html>").replace("<br>", "").contains('<'))
    }

    fun `test status bar and error panels do not render file text as html`() {
        val bar = StatusBarPanel("/data/" + evil("path") + ".parquet") {}
        bar.setNotice(evil("notice"))
        bar.update(OpenInfo("parquet", listOf(ColumnInfo("a", "Utf8")), 1, 1, false))
        val err = ErrorPanel(ErrorKind.CORRUPT, evil("error"), {})
        val banner = BannerPanel(evil("banner"), null) {}
        paint(bar, 800, 40)
        paint(err, 600, 200)
        paint(banner, 600, 40)
        waitForControlHit()
        assertEquals(listOf("/control"), sensor.paths.toList())
    }

    fun `test bidi and control characters are shown as visible escapes in cells and headers`() {
        val raw = "pay" + cp(0x202E) + "exe" + cp(0x2066) + "x" + cp(0x2069) + cp(0x0000) + cp(0x0085) + cp(0x200B) + cp(0x007F) + "-ok	TAB"
        val shown = displayText(raw)
        assertEquals("pay{U+202E}exe{U+2066}x{U+2069}{U+0000}{U+0085}{U+200B}{U+007F}-ok\tTAB", shown)
        assertTrue(shown.none { isSpoofingChar(it) })
        assertEquals("plain text with tab\t and newline-free", displayText("plain text with tab\t and newline-free"))

        val grid = gridWith("col" + cp(0x202E), raw)
        val table = grid.table
        val cell = table.getCellRenderer(0, 0).getTableCellRendererComponent(table, table.getValueAt(0, 0), false, false, 0, 0) as JLabel
        assertEquals(shown, cell.text)
        val header = table.tableHeader.defaultRenderer.getTableCellRendererComponent(
            table,
            table.getColumnName(0),
            false,
            false,
            -1,
            0,
        ) as JLabel
        assertEquals("col{U+202E}", header.text)
    }

    fun `test format characters tag characters and lone surrogates are escaped by code point`() {
        assertEquals("a{U+FEFF}b", visibleEscapes("a" + cp(0xFEFF) + "b"))
        assertEquals("{U+00AD}{U+2062}{U+206A}{U+FFF9}", visibleEscapes(cp(0xAD) + cp(0x2062) + cp(0x206A) + cp(0xFFF9)))
        assertEquals("x{U+E0041}{U+E007F}", visibleEscapes("x" + cp(0xE0041) + cp(0xE007F)))
        assertEquals("a{U+D800}b{U+DC00}", visibleEscapes("a" + "\uD800" + "b" + "\uDC00"))
        assertEquals("{U+2028}", visibleEscapes(cp(0x2028)))
    }

    fun `test legitimate text survives the escaping unchanged`() {
        val family = "\uD83D\uDC68" + cp(0x200D) + "\uD83D\uDC69" + cp(0x200D) + "\uD83D\uDC67" // man ZWJ woman ZWJ girl
        val persian = "\u0645\u06CC" + cp(0x200C) + "\u062E\u0648\u0627\u0647\u0645" // contains ZWNJ
        val cjk = "\u6F22\u5B57" + "\uD842\uDFB7" // a CJK extension B character (surrogate pair)
        val combining = "e" + cp(0x0301) + "n" + cp(0x0303)
        for (t in listOf(family, persian, cjk, combining, "tab\there")) assertEquals(t, visibleEscapes(t))
        assertEquals(family, displayText(family))
    }

    fun `test cutting never splits a surrogate pair`() {
        val pair = "\uD83D\uDE00"
        val atBoundary = "x".repeat(MAX_CELL_CHARS - 1) + pair + "tail" // the pair starts at the last kept char
        val shown = displayText(atBoundary)
        assertEquals("x".repeat(MAX_CELL_CHARS - 1) + "…", shown)
        assertTrue(shown.none { Character.isSurrogate(it) })
        val fits = "x".repeat(MAX_CELL_CHARS - 2) + pair + "tail" // the pair is the last two kept chars
        assertEquals("x".repeat(MAX_CELL_CHARS - 2) + pair + "…", displayText(fits))
        val tip = tooltipHtml("y".repeat(MAX_TOOLTIP_CHARS - 1) + pair + "tail")
        assertTrue(tip.none { Character.isSurrogate(it) })
    }

    fun `test the export preview and its error text never reach the network or render as html`() {
        val hostile = evil("preview") + "\n" + evil("preview2")
        val dialogs = mutableListOf<ExportDialog>()
        FakeSidecar(1, listOf(FakeSidecar.textReply(1, hostile))).use { fake ->
            val client = kotlinx.coroutines.runBlocking(Dispatchers.IO) { fake.client() }
            val d = ExportDialog(
                project,
                client,
                OpenInfo("parquet", listOf(ColumnInfo(evil("col"), "Utf8")), 1, 1, false),
                "/x/" + evil("file"),
            )
            dialogs += d
            try {
                waitFor { d.previewArea.text.isNotEmpty() }
                assertEquals(hostile, d.previewArea.text) // shown as text; nothing here parses HTML
                for (c in listOf(d.headingLabel, d.previewLabel, d.copyStatus)) assertEquals(true, c.getClientProperty("html.disable"))
                assertEquals(null, d.previewArea.getClientProperty(BasicHTML.propertyKey))
                Thread.sleep(300)
                assertEquals(emptyList<String>(), sensor.paths.toList())
            } finally {
                client.dispose()
                dialogs.forEach { com.intellij.openapi.util.Disposer.dispose(it.disposable) }
            }
        }
    }

    private fun waitFor(condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
        while (!condition()) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (System.nanoTime() > deadline) fail("timed out")
            Thread.sleep(5)
        }
    }
}
