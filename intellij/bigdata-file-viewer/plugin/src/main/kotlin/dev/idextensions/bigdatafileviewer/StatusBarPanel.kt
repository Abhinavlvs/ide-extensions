package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.ui.components.ActionLink
import com.intellij.ui.components.JBLabel
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import java.awt.FlowLayout
import java.awt.Font
import java.text.NumberFormat
import javax.swing.JPanel

/** Bottom bar: file path, row count, column count, format, the model's sort notice, (when capped) a Load all link and an Export... link. */
internal class StatusBarPanel(private val path: String, onLoadAll: () -> Unit) : JPanel(FlowLayout(FlowLayout.LEFT, 12, 3)) {
    private val pathLabel = JBLabel().plainText().apply { text = visibleEscapes(path) }
    private val rowsLabel = JBLabel().plainText()
    private val columnsLabel = JBLabel().plainText()
    private val formatLabel = JBLabel().plainText()
    private val noticeLabel = JBLabel(AllIcons.General.Information, JBLabel.LEFT).plainText().apply {
        foreground = UIUtil.getContextHelpForeground()
        font = font.deriveFont(Font.ITALIC)
        isVisible = false
    }

    // Only "Load all" is offered: the sidecar loads everything up to its own budget, not in steps ("Load more").
    val loadAllLink = ActionLink("Load all") { onLoadAll() }.apply {
        isVisible = false
        toolTipText =
            "Load all remaining rows (up to the sidecar's row limit); loading in steps is not supported. Loading 10M rows can use about 1.5 to 1.6 GB of memory in the sidecar"
    }

    /** What the Export... link does; the editor sets it. */
    var onExport: () -> Unit = {}
    val exportLink = ActionLink("Export...") {
        onExport()
    }.apply { toolTipText = "Export the filtered and sorted rows to CSV, JSON or SQL" }

    init {
        border = JBUI.Borders.customLineTop(com.intellij.ui.JBColor.border())
        listOf(pathLabel, rowsLabel, columnsLabel, formatLabel, noticeLabel, loadAllLink, exportLink).forEach { add(it) }
    }

    /**
     * [loadAllDone]: Load all already ran for this file. When the file is still capped then, the sidecar's budget is
     * reached and another Load all would load nothing more, so the link is hidden. [matched] is the filter's match
     * count, or null when no filter is active.
     */
    fun update(info: OpenInfo, loadAllDone: Boolean = false, matched: Long? = null) {
        rowsLabel.text = rowsText(info, matched)
        columnsLabel.text = if (info.columns.size == 1) "1 column" else "${info.columns.size} columns"
        formatLabel.text = displayText(formatName(info.format))
        loadAllLink.isVisible = info.capped && !loadAllDone
        loadAllLink.isEnabled = true // update() is the way back from setLoadingAll(true) after a cancel or failure
    }

    fun setNotice(text: String?) {
        noticeLabel.text = text?.let { displayText(it) } ?: ""
        noticeLabel.isVisible = text != null
    }

    fun setLoadingAll(loading: Boolean) {
        loadAllLink.isEnabled = !loading
        if (loading) rowsLabel.text = "loading all rows…"
    }

    /** All visible texts joined by " | ", for tests and accessibility. */
    fun summary(): String = listOf(pathLabel, rowsLabel, columnsLabel, formatLabel, noticeLabel, loadAllLink, exportLink)
        .filter { it.isVisible }
        .joinToString(" | ") { (it as? JBLabel)?.text ?: (it as ActionLink).text }

    companion object {
        /**
         * "1,234 rows" / "1 row"; capped: "N rows loaded of M" or "N+ rows loaded". If the total is unknown and the
         * file is not capped the sidecar holds every row, so it shows "N rows loaded" rather than waiting forever.
         * With a filter ([matched] not null): "412 of 2,000,000 loaded rows match".
         */
        fun rowsText(info: OpenInfo, matched: Long? = null): String {
            val nf = NumberFormat.getIntegerInstance(java.util.Locale.US)
            fun rows(n: Long) = if (n == 1L) "1 row" else "${nf.format(n)} rows"
            if (matched != null) return "${nf.format(matched)} of ${nf.format(info.loaded)} loaded rows match"
            return when {
                info.capped && info.rows != null -> "${rows(info.loaded)} loaded of ${nf.format(info.rows)}"

                info.capped -> "${nf.format(info.loaded)}+ rows loaded"

                info.rows == null -> "${rows(info.loaded)} loaded"

                // Not capped: the sidecar holds every row it could read. A different declared total is the file's claim.
                info.rows != info.loaded -> "${rows(info.loaded)} loaded (file declares ${nf.format(info.rows)})"

                else -> rows(info.rows)
            }
        }

        fun formatName(format: String): String = when (format.lowercase()) {
            "parquet" -> "Parquet"
            "avro" -> "Avro"
            else -> format
        }
    }
}
