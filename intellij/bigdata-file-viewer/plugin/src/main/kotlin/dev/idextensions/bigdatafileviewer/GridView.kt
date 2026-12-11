package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.table.JBTable
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import java.awt.Component
import java.awt.Graphics
import java.awt.Graphics2D
import java.awt.Insets
import java.awt.Point
import java.awt.Rectangle
import java.awt.event.MouseAdapter
import java.awt.event.MouseEvent
import javax.swing.JComponent
import javax.swing.JLabel
import javax.swing.JMenuItem
import javax.swing.JPopupMenu
import javax.swing.JTable
import javax.swing.SwingConstants
import javax.swing.border.Border
import javax.swing.event.TableModelEvent
import javax.swing.table.DefaultTableCellRenderer
import javax.swing.table.TableCellRenderer

/**
 * The scrollable grid over a [PagedTableModel]. No RowSorter: sorting happens in the sidecar, a header click only
 * reports the model column through [onSortClick] (the editor decides what to do) and [sortState] draws the arrow.
 * The context menu has one entry, Export Data..., which calls [onExport].
 */
internal class GridView(
    val model: PagedTableModel,
    private val onSortClick: (Int) -> Unit,
    private val onFilterClick: (modelColumn: Int, headerCell: Rectangle) -> Unit = { _, _ -> },
    onExport: () -> Unit = {},
) : JBScrollPane() {
    val table = JBTable(model)

    /** The context menu entry that opens the Export Data dialog. */
    internal val exportMenuItem = JMenuItem("Export Data...").apply { addActionListener { onExport() } }

    /** The sort whose arrow the header shows. The editor sets it. */
    var sortState: SortState = SortState()
        set(value) {
            field = value
            table.tableHeader.repaint()
        }

    /** The filters whose funnels the header highlights. The editor sets it. */
    var filterState: FilterState = FilterState()
        set(value) {
            field = value
            table.tableHeader.repaint()
        }

    private var sized = false

    init {
        table.autoResizeMode = JTable.AUTO_RESIZE_OFF
        table.cellSelectionEnabled = true // copy then exports exactly the selected cells
        val renderer = CellRenderer { model.isRowLoaded(it) }
        table.setDefaultRenderer(Any::class.java, renderer)
        for (cls in listOf(
            Number::class.java,
            Long::class.javaObjectType,
            Double::class.javaObjectType,
            Boolean::class.javaObjectType,
            String::class.java,
        )) {
            table.setDefaultRenderer(cls, renderer)
        }
        table.componentPopupMenu = JPopupMenu().apply { add(exportMenuItem) }
        table.tableHeader.reorderingAllowed = true
        table.tableHeader.defaultRenderer = SortHeaderRenderer(table.tableHeader.defaultRenderer, { sortState }, { filterState })
        table.tableHeader.addMouseListener(object : MouseAdapter() {
            override fun mouseClicked(e: MouseEvent) {
                if (e.button != MouseEvent.BUTTON1 || e.clickCount != 1 || table.tableHeader.resizingColumn != null) return
                val view = table.columnAtPoint(e.point)
                if (view < 0) return
                val modelColumn = table.convertColumnIndexToModel(view)
                // The funnel zone is the right edge of the column's current header rectangle (so resizing keeps working).
                val cell = table.tableHeader.getHeaderRect(view)
                if (funnelZone(cell).contains(e.point)) onFilterClick(modelColumn, cell) else onHeaderClick(modelColumn)
            }
        })
        sizeColumns()
        // The first page arrives asynchronously: size the columns to its content once.
        model.addTableModelListener { e ->
            if (!sized && e.type == TableModelEvent.UPDATE && model.isRowLoaded(0)) {
                sized = true
                sizeColumns()
            }
        }
        setViewportView(table)
    }

    /** What a header click does; also callable directly (tests). [modelColumn] is the model column index. */
    internal fun onHeaderClick(modelColumn: Int) = onSortClick(modelColumn)

    /** The model column whose funnel is at [p] (header coordinates), or null. What a click there opens a popup for. */
    internal fun funnelColumnAt(p: Point): Int? {
        val view = table.columnAtPoint(p)
        if (view < 0 || !funnelZone(table.tableHeader.getHeaderRect(view)).contains(p)) return null
        return table.convertColumnIndexToModel(view)
    }

    /** Initial widths: header text or first-page content width, within [MIN_WIDTH]..[MAX_WIDTH]. */
    private fun sizeColumns() {
        val rows = minOf(model.rowCount, SAMPLE_ROWS)
        val headerFm = table.tableHeader.getFontMetrics(table.tableHeader.font)
        val cellFm = table.getFontMetrics(table.font)
        for (i in 0 until table.columnModel.columnCount) {
            val col = table.columnModel.getColumn(i)
            val m = col.modelIndex
            var w = headerFm.stringWidth(model.getColumnName(m)) + JBUI.scale(HEADER_EXTRA)
            for (r in 0 until rows) {
                val v = if (model.isRowLoaded(r)) model.getValueAt(r, m) else null
                if (v != null) w = maxOf(w, cellFm.stringWidth(displayText(v.toString())) + JBUI.scale(CELL_EXTRA))
            }
            col.preferredWidth = w.coerceIn(JBUI.scale(MIN_WIDTH), JBUI.scale(MAX_WIDTH))
        }
    }

    /**
     * Wraps the L&F header renderer: the sort arrow on the sorted column, and a funnel in a reserved strip at the right
     * edge, drawn by [FunnelBorder] (so the label stays a plain JLabel that elides its text before the strip).
     */
    private class SortHeaderRenderer(
        private val delegate: TableCellRenderer,
        private val state: () -> SortState,
        private val filters: () -> FilterState,
    ) : TableCellRenderer {
        override fun getTableCellRendererComponent(
            table: JTable,
            value: Any?,
            isSelected: Boolean,
            hasFocus: Boolean,
            row: Int,
            column: Int,
        ): Component {
            // The column name comes from the file. Let the delegate set up the component with empty text, turn HTML off,
            // and only then set the real text: html.disable is read when the text changes.
            val c = delegate.getTableCellRendererComponent(table, "", isSelected, hasFocus, row, column)
            val s = state()
            if (c is JComponent) c.plainText()
            if (c is JLabel) {
                c.text = displayText(value?.toString() ?: "")
                val modelColumn = table.convertColumnIndexToModel(column)
                c.icon = if (s.column == modelColumn) (if (s.descending) AllIcons.General.ArrowDown else AllIcons.General.ArrowUp) else null
                c.horizontalTextPosition = SwingConstants.LEADING
                val base = (c.border as? FunnelBorder)?.inner ?: c.border
                c.border = FunnelBorder(base, active = modelColumn in filters().filters)
            }
            return c
        }
    }

    private companion object {
        const val MIN_WIDTH = 60
        const val MAX_WIDTH = 400
        const val HEADER_EXTRA = 40 + FUNNEL_ZONE // padding plus room for the arrow and the funnel
        const val CELL_EXTRA = 16
        const val SAMPLE_ROWS = 50
    }
}

/**
 * Theme-aware cell renderer. [isRowLoaded] tells a real null (dim `null`) from a page still loading (dim `…`).
 * Text is cut to [MAX_CELL_CHARS] before it is measured or painted, so a 10,000 character cell stays cheap.
 * Copy uses the model values, so cells whose page is not loaded yet copy as empty text.
 */
internal class CellRenderer(private val isRowLoaded: (Int) -> Boolean) : DefaultTableCellRenderer() {
    init {
        plainText() // cell text comes from the file: never HTML
    }

    override fun getTableCellRendererComponent(
        table: JTable,
        value: Any?,
        isSelected: Boolean,
        hasFocus: Boolean,
        row: Int,
        column: Int,
    ): Component {
        val full = value?.toString()
        val text = when {
            full != null -> displayText(full)
            isRowLoaded(row) -> "null"
            else -> "…"
        }
        super.getTableCellRendererComponent(table, text, isSelected, hasFocus, row, column)
        horizontalAlignment = if (value is Number) SwingConstants.RIGHT else SwingConstants.LEFT
        if (value == null && !isSelected) foreground = UIUtil.getInactiveTextColor()
        // Ellipsis comes from JLabel; the tooltip shows the (bounded) full text when the cell does not fit.
        val width = table.columnModel.getColumn(column).width
        toolTipText =
            if (full != null && (full.length > MAX_CELL_CHARS || getFontMetrics(font).stringWidth(text) + JBUI.scale(16) > width)) {
                tooltipHtml(full)
            } else {
                null
            }
        return this
    }
}

/** Width (unscaled) of the strip at the right edge of a header cell that holds the funnel. */
private const val FUNNEL_ZONE = 24

/** The funnel's click area inside the header cell [cell]. */
internal fun funnelZone(cell: Rectangle): Rectangle {
    val w = minOf(JBUI.scale(FUNNEL_ZONE), cell.width)
    return Rectangle(cell.x + cell.width - w, cell.y, w, cell.height)
}

/**
 * Border that keeps the funnel strip free on the right of a header label and paints the funnel there: full strength
 * and on a highlighted background when [active] (the column has a filter), faded otherwise. Everything else is [inner].
 */
internal class FunnelBorder(val inner: Border?, val active: Boolean) : Border {
    override fun getBorderInsets(c: Component): Insets {
        val i = inner?.getBorderInsets(c) ?: Insets(0, 0, 0, 0)
        return Insets(i.top, i.left, i.bottom, i.right + JBUI.scale(FUNNEL_ZONE))
    }

    override fun isBorderOpaque(): Boolean = false

    override fun paintBorder(c: Component, g: Graphics, x: Int, y: Int, width: Int, height: Int) {
        inner?.paintBorder(c, g, x, y, width, height)
        val zone = funnelZone(Rectangle(x, y, width, height))
        val icon = AllIcons.General.Filter
        val g2 = g.create() as Graphics2D
        try {
            if (active) {
                g2.color = JBUI.CurrentTheme.ActionButton.pressedBackground()
                g2.fillRoundRect(zone.x + 1, zone.y + 2, zone.width - 2, zone.height - 4, JBUI.scale(6), JBUI.scale(6))
            } else {
                g2.composite = java.awt.AlphaComposite.SrcOver.derive(0.45f)
            }
            icon.paintIcon(c, g2, zone.x + (zone.width - icon.iconWidth) / 2, zone.y + (zone.height - icon.iconHeight) / 2)
        } finally {
            g2.dispose()
        }
    }
}
