package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.ui.popup.JBPopup
import com.intellij.openapi.ui.popup.JBPopupFactory
import com.intellij.ui.JBColor
import com.intellij.ui.awt.RelativePoint
import com.intellij.ui.components.JBCheckBox
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBTextField
import com.intellij.util.ui.JBUI
import java.awt.FlowLayout
import java.awt.event.ActionListener
import java.awt.event.KeyEvent
import java.math.BigInteger
import javax.swing.Box
import javax.swing.BoxLayout
import javax.swing.DefaultListCellRenderer
import javax.swing.JButton
import javax.swing.JComboBox
import javax.swing.JComponent
import javax.swing.JList
import javax.swing.JPanel
import javax.swing.KeyStroke
import javax.swing.event.DocumentEvent
import javax.swing.event.DocumentListener

/** How the sidecar compares a column: the operators it offers follow from this. */
internal enum class FilterKind { TEXT, ORDERED, BOOLEAN }

private val INTEGER_TYPE = Regex("U?Int(8|16|32|64)")
private val FLOAT_TYPE = Regex("Float(16|32|64)")
private val DECIMAL_TYPE = Regex("Decimal(128|256)\\(.*")
private val DATE_TYPE = Regex("Date(32|64)")

/**
 * The comparison family of an Arrow type name (as the sidecar prints it). Strings and every type the sidecar shows as
 * text (nested, binary, time of day, dictionaries, ...) filter on their rendered text.
 */
internal fun filterKindOf(arrowType: String): FilterKind = when {
    arrowType == "Boolean" -> FilterKind.BOOLEAN

    INTEGER_TYPE.matches(arrowType) ||
        FLOAT_TYPE.matches(arrowType) ||
        DECIMAL_TYPE.matches(arrowType) ||
        DATE_TYPE.matches(arrowType) ||
        arrowType.startsWith("Timestamp(") -> FilterKind.ORDERED

    else -> FilterKind.TEXT
}

/** The operators the sidecar accepts for a column of [arrowType], in the order the popup lists them. */
internal fun operatorsFor(arrowType: String): List<FilterOp> = when (filterKindOf(arrowType)) {
    FilterKind.TEXT -> listOf(
        FilterOp.CONTAINS,
        FilterOp.NOT_CONTAINS,
        FilterOp.EQUALS,
        FilterOp.NOT_EQUALS,
        FilterOp.STARTS_WITH,
        FilterOp.ENDS_WITH,
        FilterOp.IS_NULL,
        FilterOp.NOT_NULL,
    )

    FilterKind.ORDERED -> listOf(
        FilterOp.EQUALS,
        FilterOp.NOT_EQUALS,
        FilterOp.LT,
        FilterOp.LE,
        FilterOp.GT,
        FilterOp.GE,
        FilterOp.BETWEEN,
        FilterOp.IS_NULL,
        FilterOp.NOT_NULL,
    )

    FilterKind.BOOLEAN -> listOf(FilterOp.IS_TRUE, FilterOp.IS_FALSE, FilterOp.IS_NULL, FilterOp.NOT_NULL)
}

private val I128_MAX = BigInteger.ONE.shiftLeft(127).subtract(BigInteger.ONE)
private val I128_MIN = BigInteger.ONE.shiftLeft(127).negate()
private val INT_TEXT = Regex("[+-]?[0-9]+")
private val FLOAT_TEXT = Regex("[+-]?([0-9]+\\.?[0-9]*|\\.[0-9]+)([eE][+-]?[0-9]+)?|[+-]?(inf|infinity|nan)", RegexOption.IGNORE_CASE)
private val DIGITS = Regex("[0-9]*")

/** Mirrors the sidecar's `parse::<i128>()` on the trimmed value. */
private fun isInteger(raw: String): Boolean {
    val s = raw.trim()
    return INT_TEXT.matches(s) && s.toBigInteger().let { it >= I128_MIN && it <= I128_MAX }
}

private fun isFloat(raw: String): Boolean = FLOAT_TEXT.matches(raw.trim())

/** Mirrors the sidecar's `parse_decimal`: optional sign, digits, optional `.` and digits, no exponent. */
private fun isDecimal(raw: String): Boolean {
    var s = raw.trim()
    if (s.isEmpty()) return false
    if (s[0] == '-' || s[0] == '+') s = s.substring(1)
    val dot = s.indexOf('.')
    val int = if (dot < 0) s else s.substring(0, dot)
    val frac = if (dot < 0) "" else s.substring(dot + 1)
    if (int.isEmpty() && frac.isEmpty()) return false
    return DIGITS.matches(int) && DIGITS.matches(frac.trimEnd('0'))
}

/** Mirrors the sidecar's `parse_instant`: `YYYY-MM-DD`, then (timestamps only) a time and an optional zone. */
private fun isInstant(raw: String, dateOnly: Boolean): Boolean {
    val b = raw.trim()
    var i = 0

    fun digits(n: Int): Int? {
        if (i + n > b.length) return null
        var v = 0
        for (k in i until i + n) {
            if (b[k] !in '0'..'9') return null
            v = v * 10 + (b[k] - '0')
        }
        i += n
        return v
    }

    fun expect(c: Char): Boolean = (i < b.length && b[i] == c).also { if (it) i++ }
    val yearLen = b.indexOf('-')
    if (yearLen !in 4..6) return false
    val y = digits(yearLen) ?: return false
    if (!expect('-')) return false
    val m = digits(2) ?: return false
    if (!expect('-')) return false
    val d = digits(2) ?: return false
    val leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
    val dim = when (m) {
        1, 3, 5, 7, 8, 10, 12 -> 31
        4, 6, 9, 11 -> 30
        else -> if (leap) 29 else 28
    }
    if (m !in 1..12 || d < 1 || d > dim) return false
    if (i >= b.length) return true
    if (dateOnly || b[i] !in "Tt ") return false
    i++
    val hh = digits(2) ?: return false
    if (!expect(':')) return false
    val mm = digits(2) ?: return false
    var ss = 0
    if (expect(':')) {
        ss = digits(2) ?: return false
        if (expect('.')) {
            val start = i
            while (i < b.length && b[i] in '0'..'9') i++
            if (i == start) return false
        }
    }
    if (hh > 23 || mm > 59 || ss > 59) return false
    if (i < b.length) {
        when (b[i]) {
            'Z', 'z' -> i++

            '+', '-' -> {
                i++
                val oh = digits(2) ?: return false
                var om = 0
                if (expect(':')) {
                    om = digits(2) ?: return false
                } else if (i < b.length) {
                    om = digits(2) ?: return false
                }
                if (oh > 23 || om > 59) return false
            }

            else -> return false
        }
    }
    return i == b.length
}

/**
 * Why [text] is not a usable operand for a column of [arrowType], or null when the sidecar will accept it. Text columns
 * accept anything; the other rules follow the sidecar's parsers and are never stricter than them.
 */
internal fun valueProblem(arrowType: String, text: String): String? {
    if (filterKindOf(arrowType) != FilterKind.ORDERED) return null
    return when {
        INTEGER_TYPE.matches(arrowType) -> "Enter a whole number".takeUnless { isInteger(text) }
        FLOAT_TYPE.matches(arrowType) -> "Enter a number".takeUnless { isFloat(text) }
        DECIMAL_TYPE.matches(arrowType) -> "Enter a decimal number such as 12.50".takeUnless { isDecimal(text) }
        DATE_TYPE.matches(arrowType) -> "Enter a date as YYYY-MM-DD".takeUnless { isInstant(text, dateOnly = true) }
        else -> "Enter a time such as 2024-01-31T10:00:00Z".takeUnless { isInstant(text, dateOnly = false) }
    }
}

internal fun FilterOp.needsValue(): Boolean = when (this) {
    FilterOp.IS_NULL, FilterOp.NOT_NULL, FilterOp.IS_TRUE, FilterOp.IS_FALSE -> false
    else -> true
}

internal fun FilterOp.label(): String = when (this) {
    FilterOp.CONTAINS -> "contains"
    FilterOp.NOT_CONTAINS -> "does not contain"
    FilterOp.EQUALS -> "equals"
    FilterOp.NOT_EQUALS -> "does not equal"
    FilterOp.STARTS_WITH -> "starts with"
    FilterOp.ENDS_WITH -> "ends with"
    FilterOp.LT -> "less than"
    FilterOp.LE -> "less than or equal"
    FilterOp.GT -> "greater than"
    FilterOp.GE -> "greater than or equal"
    FilterOp.BETWEEN -> "between"
    FilterOp.IS_NULL -> "is null"
    FilterOp.NOT_NULL -> "is not null"
    FilterOp.IS_TRUE -> "is true"
    FilterOp.IS_FALSE -> "is false"
}

/**
 * The filter editor of one column: operator combo (only the operators valid for the column's type), value field(s)
 * shown when the operator needs them, an Ignore case checkbox for text columns, Apply and Clear. Enter applies and
 * Escape (the popup's cancel key) closes it. [onApply] gets the new filter, or null for Clear. Nothing from the
 * file (the column name, a filter value) is ever shown as HTML.
 */
internal class FilterPopup(private val column: ColumnInfo, current: ColumnFilter?, private val onApply: (ColumnFilter?) -> Unit) {
    private val kind = filterKindOf(column.type)
    private var popup: JBPopup? = null

    val operatorCombo = JComboBox(operatorsFor(column.type).toTypedArray()).apply {
        renderer = object : DefaultListCellRenderer() {
            override fun getListCellRendererComponent(
                list: JList<*>?,
                value: Any?,
                index: Int,
                isSelected: Boolean,
                cellHasFocus: Boolean,
            ) = super.getListCellRendererComponent(list, (value as? FilterOp)?.label() ?: "", index, isSelected, cellHasFocus)
        }
    }
    val valueField = JBTextField(18).plainText()
    val value2Field = JBTextField(18).plainText()
    private val andLabel = JBLabel("and")
    private val hint = JBLabel().plainText().apply { foreground = JBColor.RED }
    val ignoreCase = JBCheckBox("Ignore case")
    val applyButton = JButton("Apply")
    val clearButton = JButton("Clear")

    val content: JPanel

    init {
        val shown = current?.takeIf { it.op in operatorsFor(column.type) }
        operatorCombo.selectedItem = shown?.op ?: operatorsFor(column.type).first()
        valueField.text = shown?.value ?: ""
        value2Field.text = shown?.value2 ?: ""
        ignoreCase.isSelected = shown?.ignoreCase ?: false

        // plainText() before the text: html.disable is read when the text is set.
        val title = JBLabel().plainText().apply { text = displayText(column.name) }
        val operandRow = JPanel(FlowLayout(FlowLayout.LEFT, 4, 0)).apply {
            add(valueField)
            add(andLabel)
            add(value2Field)
        }
        val buttons = JPanel(FlowLayout(FlowLayout.RIGHT, 4, 0)).apply {
            add(clearButton)
            add(applyButton)
        }
        content = JPanel().apply {
            layout = BoxLayout(this, BoxLayout.Y_AXIS)
            border = JBUI.Borders.empty(8)
            for (c in listOf<JComponent>(title, operatorCombo, operandRow, hint, ignoreCase, buttons)) {
                c.alignmentX = 0f
                add(c)
                add(Box.createVerticalStrut(JBUI.scale(6)))
            }
            remove(componentCount - 1)
        }

        operatorCombo.addActionListener { refresh() }
        val onEnter = ActionListener { apply() }
        valueField.addActionListener(onEnter)
        value2Field.addActionListener(onEnter)
        valueField.document.addDocumentListener(refreshOnEdit())
        value2Field.document.addDocumentListener(refreshOnEdit())
        content.registerKeyboardAction(
            onEnter,
            KeyStroke.getKeyStroke(KeyEvent.VK_ENTER, 0),
            JComponent.WHEN_ANCESTOR_OF_FOCUSED_COMPONENT,
        )
        applyButton.addActionListener(onEnter)
        clearButton.addActionListener { clear() }
        refresh()
    }

    private fun refreshOnEdit() = object : DocumentListener {
        override fun insertUpdate(e: DocumentEvent?) = refresh()

        override fun removeUpdate(e: DocumentEvent?) = refresh()

        override fun changedUpdate(e: DocumentEvent?) = refresh()
    }

    private val op: FilterOp get() = operatorCombo.selectedItem as FilterOp

    /** Shows only the fields the chosen operator uses; a number or date column cannot apply an empty value. */
    private fun refresh() {
        val o = op
        valueField.isVisible = o.needsValue()
        value2Field.isVisible = o == FilterOp.BETWEEN
        andLabel.isVisible = o == FilterOp.BETWEEN
        ignoreCase.isVisible = kind == FilterKind.TEXT && o.needsValue()
        val problem = if (!o.needsValue() || kind != FilterKind.ORDERED) {
            null
        } else {
            val fields = if (o == FilterOp.BETWEEN) listOf(valueField, value2Field) else listOf(valueField)
            fields.firstNotNullOfOrNull { f -> if (f.text.isBlank()) "" else valueProblem(column.type, f.text) }
        }
        applyButton.isEnabled = problem == null
        hint.text = problem ?: ""
        hint.isVisible = !problem.isNullOrEmpty()
        content.revalidate()
        content.repaint()
        popup?.pack(true, true)
    }

    /** The filter the controls describe (the column name is a placeholder: [FilterState.toWire] sets it). */
    internal fun currentFilter(): ColumnFilter {
        val o = op
        return ColumnFilter(
            column = "",
            op = o,
            value = if (o.needsValue()) valueField.text else null,
            value2 = if (o == FilterOp.BETWEEN) value2Field.text else null,
            ignoreCase = ignoreCase.isVisible && ignoreCase.isSelected,
        )
    }

    /** Apply (and Enter): hands the filter on and closes. Does nothing while the Apply button is disabled. */
    fun apply() {
        if (!applyButton.isEnabled) return
        val f = currentFilter()
        popup?.cancel()
        onApply(f)
    }

    /** Clear: removes the column's filter and closes. */
    fun clear() {
        popup?.cancel()
        onApply(null)
    }

    /** Opens the popup at [at]. Escape or a click outside closes it without applying. */
    fun show(at: RelativePoint) {
        val p = JBPopupFactory.getInstance()
            .createComponentPopupBuilder(content, if (valueField.isVisible) valueField else operatorCombo)
            .setRequestFocus(true)
            .setFocusable(true)
            .setResizable(false)
            .setMovable(false)
            .setCancelOnClickOutside(true)
            .setCancelKeyEnabled(true)
            .createPopup()
        popup = p
        p.show(at)
    }
}
