package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.ui.components.JBLabel
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import com.intellij.util.ui.components.BorderLayoutPanel
import java.awt.FlowLayout
import java.awt.Font
import java.awt.GridBagConstraints
import java.awt.GridBagLayout
import javax.swing.JButton
import javax.swing.JPanel

/** Centered failure view: a title for the error [kind], the sidecar's [message], an optional hint and a Retry button. */
internal class ErrorPanel(val kind: ErrorKind, val message: String, onRetry: () -> Unit) : JPanel(GridBagLayout()) {
    val titleLabel = JBLabel(titleFor(kind), AllIcons.General.Error, JBLabel.LEFT).apply {
        font = font.deriveFont(Font.BOLD, font.size2D + 3f)
    }
    val messageLabel = JBLabel(htmlWrap(message))
    val hintLabel: JBLabel? = hintFor(kind)?.let { JBLabel(htmlWrap(it)).apply { foreground = UIUtil.getContextHelpForeground() } }
    val retryButton = JButton("Retry").apply { addActionListener { once(this, onRetry) } }

    init {
        val c = GridBagConstraints().apply {
            gridx = 0
            gridy = GridBagConstraints.RELATIVE
            insets = JBUI.insets(4)
        }
        add(titleLabel, c)
        add(messageLabel, c)
        hintLabel?.let { add(it, c) }
        add(retryButton, c)
    }

    companion object {
        /** Disables [button] before running [action], so a double click cannot start a second open. */
        internal fun once(button: JButton, action: () -> Unit) {
            if (!button.isEnabled) return
            button.isEnabled = false
            action()
        }

        fun titleFor(kind: ErrorKind): String = when (kind) {
            ErrorKind.CORRUPT -> "Corrupt file"
            ErrorKind.UNSUPPORTED_CODEC -> "Unsupported compression codec"
            ErrorKind.EMPTY -> "Empty file"
            ErrorKind.IO -> "I/O error"
            ErrorKind.CANCELLED -> "Cancelled"
        }

        fun hintFor(kind: ErrorKind): String? = if (kind == ErrorKind.UNSUPPORTED_CODEC) {
            "Parquet supports uncompressed, snappy, gzip and zstd; re-save the file with one of them (for example " +
                "without compression). Avro supports null, deflate and snappy."
        } else {
            null
        }

        private fun htmlWrap(s: String): String =
            "<html><body style='width: 420px'>" + com.intellij.openapi.util.text.StringUtil.escapeXmlEntities(visibleEscapes(s)) +
                "</body></html>"
    }
}

/** A slim one-line notice with an optional action button, shown above the grid. */
internal class BannerPanel(text: String, actionText: String?, onAction: () -> Unit) : BorderLayoutPanel() {
    val label = JBLabel(AllIcons.General.Warning, JBLabel.LEFT).plainText().apply { this.text = visibleEscapes(text) }
    val actionButton: JButton? = actionText?.let { t -> JButton(t).apply { addActionListener { onAction() } } }

    init {
        border = JBUI.Borders.empty(2, 8)
        addToCenter(label)
        actionButton?.let {
            addToRight(
                JPanel(FlowLayout(FlowLayout.RIGHT, 0, 0)).apply {
                    isOpaque = false
                    add(it)
                },
            )
        }
    }
}
