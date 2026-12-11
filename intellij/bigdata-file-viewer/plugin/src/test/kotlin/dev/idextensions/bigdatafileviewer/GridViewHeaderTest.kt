package dev.idextensions.bigdatafileviewer

import com.intellij.testFramework.fixtures.BasePlatformTestCase
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.awt.Point
import java.awt.event.MouseEvent
import java.nio.file.Paths
import javax.swing.JLabel

/** Header geometry (funnel click versus sort click), the funnel highlight, and the filter popup's operators and results. */
class GridViewHeaderTest : BasePlatformTestCase() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val models = mutableListOf<PagedTableModel>()
    private val clients = mutableListOf<SidecarClient>()

    override fun tearDown() {
        try {
            models.forEach { it.dispose() }
            clients.forEach { it.dispose() }
            scope.cancel()
        } finally {
            super.tearDown()
        }
    }

    private fun grid(
        sorts: MutableList<Int>,
        filters: MutableList<Int>,
        columns: List<ColumnInfo> = listOf(ColumnInfo("a", "Utf8"), ColumnInfo("b", "Int64")),
    ): GridView {
        val source = object : PageSource {
            override suspend fun page(offset: Int, limit: Int) = DecodedPage(columns.map { it.name }, emptyList())
            override suspend fun sort(column: String?, desc: Boolean) {}
            override suspend fun filter(filters: List<ColumnFilter>) = FilterResult(0, 0)
        }
        val model = PagedTableModel(source, OpenInfo("parquet", columns, 0, 0, false), scope).also { models += it }
        val g = GridView(model, { sorts += it }, { column, _ -> filters += column })
        for (i in 0 until columns.size) g.table.columnModel.getColumn(i).width = 100
        g.table.tableHeader.setSize(100 * columns.size, 24)
        return g
    }

    private fun click(g: GridView, x: Int) {
        val h = g.table.tableHeader
        h.dispatchEvent(MouseEvent(h, MouseEvent.MOUSE_CLICKED, 0, 0, x, 10, 1, false, MouseEvent.BUTTON1))
    }

    fun `test a click on the funnel opens the filter and does not sort, anywhere else sorts`() {
        val sorts = mutableListOf<Int>()
        val filters = mutableListOf<Int>()
        val g = grid(sorts, filters)
        click(g, 95) // funnel strip of column 0
        assertEquals(listOf(0), filters)
        assertEquals(emptyList<Int>(), sorts)
        click(g, 150) // text of column 1
        assertEquals(listOf(1), sorts)
        click(g, 195) // funnel strip of column 1
        assertEquals(listOf(0, 1), filters)
        assertEquals(listOf(1), sorts)
        click(g, 5)
        assertEquals(listOf(1, 0), sorts)
    }

    fun `test the funnel follows the current column rectangle after a resize or a reorder`() {
        val sorts = mutableListOf<Int>()
        val filters = mutableListOf<Int>()
        val g = grid(sorts, filters)
        g.table.columnModel.getColumn(0).width = 200
        assertEquals("old funnel spot is now text", null, g.funnelColumnAt(Point(95, 10)))
        click(g, 195)
        assertEquals(listOf(0), filters)
        g.table.columnModel.moveColumn(0, 1) // model column 0 is now the second view column
        g.table.columnModel.getColumn(0).width = 100
        g.table.columnModel.getColumn(1).width = 100
        click(g, 195)
        assertEquals(listOf(0, 0), filters)
        click(g, 50)
        assertEquals("the sort click reports the model column", listOf(1), sorts)
    }

    fun `test a click while the column is being resized neither sorts nor filters`() {
        val sorts = mutableListOf<Int>()
        val filters = mutableListOf<Int>()
        val g = grid(sorts, filters)
        g.table.tableHeader.resizingColumn = g.table.columnModel.getColumn(0)
        click(g, 95)
        click(g, 10)
        assertEquals(emptyList<Int>(), sorts + filters)
    }

    fun `test the funnel is highlighted only for a column with an active filter`() {
        val g = grid(mutableListOf(), mutableListOf())
        fun active(view: Int): Boolean {
            val h = g.table.tableHeader
            val c = h.defaultRenderer.getTableCellRendererComponent(g.table, g.table.getColumnName(view), false, false, -1, view) as JLabel
            return (c.border as FunnelBorder).active
        }
        assertEquals(listOf(false, false), listOf(active(0), active(1)))
        g.filterState = FilterState().with(1, ColumnFilter("", FilterOp.EQUALS, "3"))
        assertEquals(listOf(false, true), listOf(active(0), active(1)))
        g.filterState = FilterState()
        assertEquals(listOf(false, false), listOf(active(0), active(1)))
        // The border is rebuilt from the label's own border every time, never nested.
        val c = g.table.tableHeader.defaultRenderer.getTableCellRendererComponent(g.table, "a", false, false, -1, 0) as JLabel
        assertFalse((c.border as FunnelBorder).inner is FunnelBorder)
    }

    fun `test sort icon and header text stay on the label`() {
        val g = grid(mutableListOf(), mutableListOf())
        g.sortState = SortState(1, true)
        val h = g.table.tableHeader
        val a = h.defaultRenderer.getTableCellRendererComponent(g.table, "a", false, false, -1, 0) as JLabel
        assertNull(a.icon)
        val b = h.defaultRenderer.getTableCellRendererComponent(g.table, "b", false, false, -1, 1) as JLabel
        assertEquals(com.intellij.icons.AllIcons.General.ArrowDown, b.icon)
        assertEquals("b", b.text)
    }

    // ---- operators -------------------------------------------------------------------------------------------

    fun `test operator lists per type`() {
        val text = listOf("contains", "not_contains", "equals", "not_equals", "starts_with", "ends_with", "is_null", "not_null")
        val ordered = listOf("equals", "not_equals", "lt", "le", "gt", "ge", "between", "is_null", "not_null")
        val bool = listOf("is_true", "is_false", "is_null", "not_null")
        fun ops(t: String) = operatorsFor(t).map { it.wire }
        for (t in listOf(
            "Utf8",
            "LargeUtf8",
            "Struct(a: Int32)",
            "List(Int32)",
            "Map(...)",
            "Binary",
            "Time64(Microsecond)",
            "Dictionary(Int8, Utf8)",
        )) {
            assertEquals(t, text, ops(t))
        }
        for (t in listOf(
            "Int8", "Int64", "UInt16", "UInt64", "Float16", "Float64", "Decimal128(10, 2)", "Decimal256(40, 5)",
            "Date32", "Date64", "Timestamp(Microsecond, None)", "Timestamp(Nanosecond, Some(\"UTC\"))",
        )) {
            assertEquals(t, ordered, ops(t))
        }
        assertEquals(bool, ops("Boolean"))
    }

    /** Every column of every readable fixture: the offered operators are exactly ones the real sidecar accepts. */
    fun `test every offered operator is accepted by the sidecar for every fixture column`() {
        val names = listOf("flat", "nested", "nullable", "logical", "types").flatMap { listOf("$it.parquet", "$it.avro") } + "zstd.parquet"
        val kindsSeen = mutableSetOf<FilterKind>()
        for (name in names) {
            val c = runBlocking(Dispatchers.IO) { SidecarClient(Paths.get(System.getProperty("bdfv.sidecar.path"))) }.also { clients += it }
            val info = runBlocking(Dispatchers.IO) {
                withTimeout(60_000) { c.open(Paths.get("..", "fixtures", name).toAbsolutePath().normalize().toString()) }
            }
            for (col in info.columns) {
                val kind = filterKindOf(col.type)
                kindsSeen += kind
                val v = if (kind == FilterKind.ORDERED && Regex("Date|Timestamp").containsMatchIn(col.type)) "2024-01-01" else "1"
                for (op in operatorsFor(col.type)) {
                    val f = ColumnFilter(col.name, op, v.takeIf { op.needsValue() }, v.takeIf { op == FilterOp.BETWEEN })
                    runBlocking(Dispatchers.IO) { withTimeout(60_000) { c.filter(listOf(f)) } } // throws when the sidecar rejects it
                }
            }
        }
        assertEquals(FilterKind.entries.toSet(), kindsSeen)
    }

    // ---- popup -----------------------------------------------------------------------------------------------

    private fun popup(type: String, current: ColumnFilter? = null, out: MutableList<ColumnFilter?>) =
        FilterPopup(ColumnInfo("col", type), current) { out += it }

    fun `test apply builds the filter from the controls and the value fields follow the operator`() {
        val out = mutableListOf<ColumnFilter?>()
        val p = popup("Int64", out = out)
        assertEquals(FilterOp.EQUALS, p.operatorCombo.selectedItem)
        assertFalse("a number column cannot apply an empty value", p.applyButton.isEnabled)
        p.valueField.text = "5"
        assertTrue(p.applyButton.isEnabled)
        assertFalse(p.value2Field.isVisible)
        assertFalse("numbers have no case", p.ignoreCase.isVisible)
        p.operatorCombo.selectedItem = FilterOp.BETWEEN
        assertTrue(p.value2Field.isVisible)
        assertFalse(p.applyButton.isEnabled)
        p.value2Field.text = "9"
        p.apply()
        assertEquals(listOf<ColumnFilter?>(ColumnFilter("", FilterOp.BETWEEN, "5", "9")), out)

        out.clear()
        val n = popup("Int64", out = out)
        n.operatorCombo.selectedItem = FilterOp.NOT_NULL
        assertFalse(n.valueField.isVisible)
        n.apply()
        assertEquals(listOf<ColumnFilter?>(ColumnFilter("", FilterOp.NOT_NULL)), out)
    }

    private fun enabledFor(type: String, v: String, op: FilterOp = FilterOp.EQUALS, v2: String = ""): Boolean {
        val p = popup(type, out = mutableListOf())
        p.operatorCombo.selectedItem = op
        p.valueField.text = v
        p.value2Field.text = v2
        return p.applyButton.isEnabled
    }

    fun `test an invalid number or date keeps apply disabled with a hint`() {
        val out = mutableListOf<ColumnFilter?>()
        val p = popup("Int64", out = out)
        p.valueField.text = "abc"
        assertFalse(p.applyButton.isEnabled)
        p.apply()
        assertEquals(emptyList<ColumnFilter?>(), out)
        p.valueField.text = "12"
        assertTrue(p.applyButton.isEnabled)
        assertFalse(enabledFor("Int64", "1.5"))
        assertFalse(enabledFor("Int64", "170141183460469231731687303715884105728")) // 2^127
        assertFalse(enabledFor("Float64", "1,5"))
        assertFalse(enabledFor("Decimal128(10, 2)", "1e3"))
        assertFalse(enabledFor("Decimal128(10, 2)", "."))
        assertFalse(enabledFor("Date32", "2024-02-30"))
        assertFalse(enabledFor("Date32", "2024-01-01T10:00:00"))
        assertFalse(enabledFor("Timestamp(Microsecond, None)", "yesterday"))
        assertFalse(enabledFor("Timestamp(Microsecond, None)", "2024-01-01T25:00:00Z"))
    }

    fun `test between needs both bounds valid`() {
        assertTrue(enabledFor("Int64", "1", FilterOp.BETWEEN, "9"))
        assertFalse(enabledFor("Int64", "1", FilterOp.BETWEEN, "x"))
        assertFalse(enabledFor("Int64", "x", FilterOp.BETWEEN, "9"))
        assertFalse(enabledFor("Date32", "2024-01-01", FilterOp.BETWEEN, ""))
        assertTrue(enabledFor("Date32", "2024-01-01", FilterOp.BETWEEN, "2024-12-31"))
    }

    fun `test text columns accept any value and no value operators ignore the fields`() {
        assertTrue(enabledFor("Utf8", "<html>abc ((", FilterOp.CONTAINS))
        assertTrue(enabledFor("Utf8", "", FilterOp.EQUALS))
        assertTrue(enabledFor("Struct(a: Int32)", "anything", FilterOp.CONTAINS))
        assertTrue(enabledFor("Int64", "abc", FilterOp.IS_NULL))
    }

    fun `test forms the sidecar accepts are not rejected`() {
        for (v in listOf("+5", "-5", " 7 ", "0005")) assertTrue(v, enabledFor("Int64", v))
        for (v in listOf("1.5", "-.5", "5.", "+1e3", "1E-2", "inf", "-Infinity", "NaN", " 2 ")) assertTrue(v, enabledFor("Float64", v))
        for (v in listOf("12.50", "-0.1", "+3", ".5", "5.", "007.100")) assertTrue(v, enabledFor("Decimal128(10, 2)", v))
        for (v in listOf("2024-02-29", "20240-01-01", " 2024-01-31 ")) assertTrue(v, enabledFor("Date32", v))
        val ts = listOf(
            "2024-01-31",
            "2024-01-31T10:00Z",
            "2024-01-31 10:00:00",
            "2024-01-31t10:00:00.123456789123z",
            "2024-01-31T10:00:00+02:00",
            "2024-01-31T10:00:00-0230",
            "2024-01-31T10:00:00+02",
        )
        for (v in ts) assertTrue(v, enabledFor("Timestamp(Nanosecond, Some(\"UTC\"))", v))
    }

    fun `test text apply carries ignore case only while the operator uses a value`() {
        val out = mutableListOf<ColumnFilter?>()
        val p = popup("Utf8", out = out)
        assertTrue(p.ignoreCase.isVisible)
        p.valueField.text = "Ab"
        p.ignoreCase.isSelected = true
        p.operatorCombo.selectedItem = FilterOp.STARTS_WITH
        p.apply()
        assertEquals(ColumnFilter("", FilterOp.STARTS_WITH, "Ab", null, true), out.single())

        out.clear()
        p.operatorCombo.selectedItem = FilterOp.IS_NULL
        assertFalse(p.ignoreCase.isVisible)
        p.apply()
        assertEquals(ColumnFilter("", FilterOp.IS_NULL), out.single())
    }

    fun `test the popup shows the current filter and clear removes it`() {
        val out = mutableListOf<ColumnFilter?>()
        val p = popup("Utf8", ColumnFilter("col", FilterOp.ENDS_WITH, "x", ignoreCase = true), out)
        assertEquals(FilterOp.ENDS_WITH, p.operatorCombo.selectedItem)
        assertEquals("x", p.valueField.text)
        assertTrue(p.ignoreCase.isSelected)
        p.clear()
        assertEquals(listOf<ColumnFilter?>(null), out)
    }

    fun `test the combo lists only the operators of the column type`() {
        val p = popup("Boolean", out = mutableListOf())
        assertEquals(operatorsFor("Boolean"), (0 until p.operatorCombo.itemCount).map { p.operatorCombo.getItemAt(it) })
    }
}
