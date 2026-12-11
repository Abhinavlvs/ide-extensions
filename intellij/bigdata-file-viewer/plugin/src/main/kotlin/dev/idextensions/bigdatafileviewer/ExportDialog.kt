package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.Disposable
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.fileChooser.FileChooserFactory
import com.intellij.openapi.fileChooser.FileSaverDescriptor
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.DialogWrapper
import com.intellij.openapi.ui.Messages
import com.intellij.openapi.ui.ValidationInfo
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.ui.JBColor
import com.intellij.ui.JBIntSpinner
import com.intellij.ui.components.ActionLink
import com.intellij.ui.components.JBCheckBox
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.components.JBTextArea
import com.intellij.ui.components.JBTextField
import com.intellij.ui.dsl.listCellRenderer.textListCellRenderer
import com.intellij.util.Alarm
import com.intellij.util.ui.FormBuilder
import com.intellij.util.ui.JBUI
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import java.awt.BorderLayout
import java.awt.Dimension
import java.awt.Font
import java.awt.datatransfer.StringSelection
import java.awt.event.ActionEvent
import java.nio.file.Files
import java.nio.file.InvalidPathException
import java.nio.file.LinkOption
import java.nio.file.Path
import java.nio.file.Paths
import java.text.NumberFormat
import java.util.Locale
import javax.swing.JButton
import javax.swing.JComboBox
import javax.swing.JComponent
import javax.swing.JPanel
import javax.swing.event.DocumentEvent
import javax.swing.event.DocumentListener

/**
 * The Export Data dialog: format and options, the output file, a preview of the first [PREVIEW_ROWS] rows, Copy to
 * Clipboard and Export to File (the dialog's OK; [request] holds what to write once it closed with OK, the editor runs it
 * as a background task). Everything shown that comes from the file (the preview, error messages) is plain text, never HTML.
 *
 * The preview comes from the sidecar's `export_text` off the EDT, 300 ms after the last option change; a newer request
 * cancels the older one and only the newest result is shown. The preview text is shown with control and invisible
 * characters made visible (`{U+XXXX}`) in a read-only text area, so it is not what Copy and Export write: those write the
 * exact text. Copy fetches the whole text first; when it does not fit the sidecar's text cap it would end mid-row, so
 * nothing reaches the clipboard, Copy is disabled and the dialog points to Export to File.
 *
 * [sourcePath] is the open file: the default output is `<stem>.csv|json|sql` next to it. [filtered] says the view has an
 * active filter (the heading counts matches). [loadAllHook] runs the editor's Load all and reports its result on the EDT.
 */
internal class ExportDialog(
    private val project: Project?,
    private val client: SidecarClient,
    info: OpenInfo,
    private val sourcePath: String,
    private val filtered: Boolean = false,
    loadAllDone: Boolean = false,
    private val loadAllHook: ((LoadResult?) -> Unit) -> Unit = { it(null) },
) : DialogWrapper(project, true) {
    private var info = info
    private var loadAllDone = loadAllDone
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val alarm = Alarm(Alarm.ThreadToUse.SWING_THREAD, disposable)

    // ---- test hooks ------------------------------------------------------------------------------------------

    /** Asks whether to replace an existing file. Tests replace it. */
    internal var confirmOverwrite: (String) -> Boolean = { path ->
        Messages.showYesNoDialog(
            project,
            "The file already exists:\n${visibleEscapes(path)}\n\nOverwrite it?",
            "Overwrite File",
            "Overwrite",
            "Cancel",
            Messages.getWarningIcon(),
        ) == Messages.YES
    }

    /** Opens the save chooser for the given current path and returns the chosen path, or null. Tests replace it. */
    internal var chooseFile: (String) -> String? = { current -> showSaveChooser(current) }

    /** Largest text Copy fetches (null: the sidecar's cap). Tests lower it to reach the truncated case. */
    internal var copyMaxBytes: Int? = null

    /** Fetches the whole text for Copy (off the EDT). Tests replace it to hold a reply back. */
    internal var copyText: suspend (ExportFormat, ExportOptions, Int?) -> ExportText = { f, o, max -> client.exportText(f, o, null, max) }

    // ---- controls --------------------------------------------------------------------------------------------

    internal val formatCombo = JComboBox(ExportFormat.entries.toTypedArray()).apply {
        renderer = textListCellRenderer { it?.let(::formatLabel) }
    }
    internal val transposeBox = JBCheckBox("Transpose")
    internal val headerBox = JBCheckBox("Add column header", true)
    internal val rowHeaderBox = JBCheckBox("Add row header")
    internal val neutraliseBox = JBCheckBox("Neutralise spreadsheet formulas", true).apply {
        toolTipText = "Prefix a text cell that starts with = + - @ tab or CR with ' so a spreadsheet does not run it"
    }
    internal val tableField = JBTextField().apply { emptyText.text = "defaults to the file name" }
    internal val rowsSpinner = JBIntSpinner(1000, 1, MAX_ROWS_PER_STATEMENT)
    internal val pathField = JBTextField(defaultOutputPath(sourcePath, ExportFormat.CSV))
    private val browseButton = JButton("Browse...")
    private var pathEdited = false
    private var settingPath = false

    internal val headingLabel = JBLabel().plainText()
    internal val cappedNote = textNote()
    internal val loadAllLink = ActionLink("Load all") { startLoadAll() }
    internal val sqlNote = textNote(SQL_DIALECT_NOTE)
    internal val errorNote = textNote().apply { foreground = JBColor.RED }
    internal val copyStatus = JBLabel().plainText()
    internal val previewLabel = JBLabel(
        "Preview of the first $PREVIEW_ROWS rows, escaped: control and invisible characters show as {U+XXXX}",
    ).plainText()
    internal val previewArea = JBTextArea().apply {
        isEditable = false
        font = Font(Font.MONOSPACED, Font.PLAIN, font.size)
    }

    private val copyAction = object : DialogWrapperAction("Copy to Clipboard") {
        override fun doAction(e: ActionEvent) = copyToClipboard()
    }

    // ---- state -----------------------------------------------------------------------------------------------

    /** Set by [tryExport] (and so by OK): what the editor should write. */
    internal var request: ExportRequest? = null
        private set
    private var previewGeneration = 0

    @Volatile
    private var previewRequestId = 0
    private var loadingAll = false
    private var copyBlocked = false
    private var copying = false

    /** Bumped by every option change and Load all; a Copy reply for an older value is dropped. */
    private var copyGeneration = 0

    internal val format: ExportFormat get() = formatCombo.selectedItem as ExportFormat

    /** The options of the current controls; CSV-only options are off for the other formats (the sidecar refuses them there). */
    internal fun currentOptions(): ExportOptions {
        val csv = format == ExportFormat.CSV
        return ExportOptions(
            header = headerBox.isSelected,
            rowHeader = csv && rowHeaderBox.isSelected,
            transpose = csv && transposeBox.isSelected,
            neutraliseFormulas = neutraliseBox.isSelected,
            tableName = tableField.text.trim().ifEmpty { null },
            rowsPerStatement = rowsSpinner.number,
        )
    }

    internal val copyEnabled: Boolean get() = copyAction.isEnabled
    internal val exportEnabled: Boolean get() = okAction.isEnabled
    internal val isLoadingAll: Boolean get() = loadingAll

    init {
        title = "Export Data"
        setOKButtonText("Export to File")
        Disposer.register(disposable, Disposable { scope.cancel() })
        init()
        wireListeners()
        updateHeading()
        updateEnabled()
        refreshPreview()
    }

    override fun createActions() = arrayOf(copyAction, okAction, cancelAction)

    override fun createCenterPanel(): JComponent {
        val pathRow = JPanel(BorderLayout(JBUI.scale(6), 0)).apply {
            add(pathField, BorderLayout.CENTER)
            add(browseButton, BorderLayout.EAST)
        }
        val cappedRow = JPanel(BorderLayout(JBUI.scale(8), 0)).apply {
            add(cappedNote, BorderLayout.CENTER)
            add(loadAllLink, BorderLayout.EAST)
        }
        val scroll = JBScrollPane(previewArea).apply { preferredSize = Dimension(JBUI.scale(680), JBUI.scale(220)) }
        return FormBuilder.createFormBuilder()
            .addComponent(headingLabel)
            .addComponent(cappedRow)
            .addLabeledComponent("Extractor:", formatCombo)
            .addComponent(transposeBox)
            .addComponent(headerBox)
            .addComponent(rowHeaderBox)
            .addComponent(neutraliseBox)
            .addLabeledComponent("Table name:", tableField)
            .addLabeledComponent("Rows per statement:", rowsSpinner)
            .addLabeledComponent("Output file:", pathRow)
            .addComponent(sqlNote)
            .addComponent(errorNote)
            .addComponent(copyStatus)
            .addComponent(previewLabel)
            .addComponentFillVertically(scroll, 0)
            .panel
    }

    override fun getPreferredFocusedComponent(): JComponent = formatCombo

    // ---- option handling -------------------------------------------------------------------------------------

    private fun wireListeners() {
        formatCombo.addActionListener {
            if (!pathEdited) setPath(defaultOutputPath(sourcePath, format))
            optionsChanged()
        }
        for (box in listOf(transposeBox, headerBox, rowHeaderBox, neutraliseBox)) box.addActionListener { optionsChanged() }
        rowsSpinner.addChangeListener { optionsChanged() }
        tableField.document.addDocumentListener(
            object : DocumentListener {
                override fun insertUpdate(e: DocumentEvent) = optionsChanged()

                override fun removeUpdate(e: DocumentEvent) = optionsChanged()

                override fun changedUpdate(e: DocumentEvent) = optionsChanged()
            },
        )
        pathField.document.addDocumentListener(
            object : DocumentListener {
                override fun insertUpdate(e: DocumentEvent) = typed()

                override fun removeUpdate(e: DocumentEvent) = typed()

                override fun changedUpdate(e: DocumentEvent) = typed()

                private fun typed() {
                    if (!settingPath) pathEdited = true
                }
            },
        )
        browseButton.addActionListener {
            chooseFile(pathField.text.trim())?.let {
                setPath(it)
                pathEdited = true
            }
        }
    }

    private fun setPath(p: String) {
        settingPath = true
        try {
            pathField.text = p
        } finally {
            settingPath = false
        }
    }

    /** Enables the controls that apply to the chosen format. */
    private fun updateEnabled() {
        val csv = format == ExportFormat.CSV
        val sql = format == ExportFormat.SQL_MULTI || format == ExportFormat.SQL_SINGLE
        for (box in listOf(transposeBox, headerBox, rowHeaderBox, neutraliseBox)) box.isEnabled = csv
        tableField.isEnabled = sql
        rowsSpinner.isEnabled = format == ExportFormat.SQL_MULTI
        sqlNote.isVisible = sql
        okAction.isEnabled = !loadingAll
        copyAction.isEnabled = !loadingAll && !copyBlocked && !copying
        loadAllLink.isEnabled = !loadingAll // first: setEnabled was seen to restore the previous visibility, so isVisible is set last
        loadAllLink.isVisible = info.capped && !loadAllDone
    }

    private fun optionsChanged() {
        copyGeneration++ // a Copy still running is for the old options
        copyBlocked = false // a different text may fit
        copyStatus.text = ""
        updateEnabled()
        alarm.cancelAllRequests()
        alarm.addRequest({ refreshPreview() }, PREVIEW_DEBOUNCE_MS)
    }

    private fun updateHeading() {
        headingLabel.text = headingText(info, filtered)
        val n = NumberFormat.getIntegerInstance(Locale.US).format(info.loaded)
        cappedNote.text = when {
            !info.capped -> ""
            loadAllDone -> "Load all reached its limit: only the $n loaded rows can be exported, the file has more."
            else -> "The file is capped: only the $n loaded rows are exported."
        }
        cappedNote.isVisible = info.capped
    }

    // ---- Load all --------------------------------------------------------------------------------------------

    private fun startLoadAll() {
        if (loadingAll) return
        loadingAll = true
        copyStatus.text = "Loading all rows..."
        updateEnabled()
        loadAllHook { result -> onLoadAllDone(result) }
    }

    private fun onLoadAllDone(r: LoadResult?) {
        loadingAll = false
        if (isDisposed) return
        copyGeneration++
        copyBlocked = false
        if (r != null) {
            info = info.copy(loaded = r.loaded, capped = r.capped, matched = r.matched)
            loadAllDone = true
            copyStatus.text = if (r.capped) "Load all stopped at its limit." else "All rows are loaded."
        } else {
            copyStatus.text = "Load all did not finish."
        }
        updateHeading()
        updateEnabled()
        alarm.cancelAllRequests()
        refreshPreview()
    }

    // ---- preview ---------------------------------------------------------------------------------------------

    /** Requests the preview now (on the EDT). A request still running is cancelled and its result dropped. */
    internal fun refreshPreview() {
        val generation = ++previewGeneration
        val previous = previewRequestId
        if (previous != 0) client.cancel(previous)
        val fmt = format
        val options = currentOptions()
        scope.launch {
            val result = try {
                Result.success(client.exportText(fmt, options, PREVIEW_ROWS, PREVIEW_MAX_BYTES) { previewRequestId = it })
            } catch (e: CancellationException) {
                throw e
            } catch (e: ViewerException) {
                Result.failure(e)
            } catch (e: Exception) {
                EDITOR_LOG.warn("Unexpected failure while building the export preview", e)
                Result.failure(ViewerException(ErrorKind.IO, e.message ?: e.javaClass.simpleName))
            }
            ApplicationManager.getApplication().invokeLater(
                { if (!isDisposed && generation == previewGeneration) showPreview(result) },
                ModalityState.any(),
            )
        }
    }

    private fun showPreview(result: Result<ExportText>) {
        val text = result.getOrNull()
        if (text != null) {
            previewArea.text = visibleEscapes(text.text, keepNewlines = true)
            previewArea.caretPosition = 0
            errorNote.text = ""
            errorNote.isVisible = false
            return
        }
        val e = result.exceptionOrNull() as? ViewerException
        if (e?.kind == ErrorKind.CANCELLED) return
        previewArea.text = ""
        errorNote.text = visibleEscapes(e?.message ?: "The preview failed", keepNewlines = true)
        errorNote.isVisible = true
    }

    // ---- Copy ------------------------------------------------------------------------------------------------

    /**
     * Copies the whole export text. When the sidecar had to cut it ([ExportText.truncated], it would end mid-row) nothing
     * is copied: Copy is disabled until an option changes and the dialog says to use Export to File. A reply that arrives
     * after an option change (or Load all) is dropped: it is for the old text, so it neither reaches the clipboard nor sets
     * the status or the disabled state.
     */
    internal fun copyToClipboard() {
        if (copying || loadingAll) return
        copying = true
        copyStatus.text = "Copying..."
        updateEnabled()
        val generation = copyGeneration
        val fmt = format
        val options = currentOptions()
        scope.launch {
            val result = try {
                Result.success(copyText(fmt, options, copyMaxBytes))
            } catch (e: CancellationException) {
                throw e
            } catch (e: ViewerException) {
                Result.failure(e)
            } catch (e: Exception) {
                Result.failure(ViewerException(ErrorKind.IO, e.message ?: e.javaClass.simpleName))
            }
            ApplicationManager.getApplication().invokeLater(
                { if (!isDisposed) onCopyResult(result, generation) },
                ModalityState.any(),
            )
        }
    }

    private fun onCopyResult(result: Result<ExportText>, generation: Int) {
        copying = false
        if (generation != copyGeneration) {
            updateEnabled()
            return
        }
        val text = result.getOrNull()
        when {
            text == null -> copyStatus.text = "Copy failed: " + visibleEscapes(result.exceptionOrNull()?.message ?: "unknown error")

            text.truncated -> {
                copyBlocked = true
                copyStatus.text = "Too large to copy (the text is cut at ${PREVIEW_COPY_LIMIT_TEXT}): use Export to File."
            }

            else -> {
                CopyPasteManager.getInstance().setContents(StringSelection(text.text))
                copyStatus.text = "Copied ${NumberFormat.getIntegerInstance(Locale.US).format(text.text.length)} characters."
            }
        }
        updateEnabled()
    }

    // ---- Export ----------------------------------------------------------------------------------------------

    override fun doValidate(): ValidationInfo? =
        if (pathField.text.isBlank()) ValidationInfo("Choose the file to write", pathField) else null

    /**
     * Checks the output path, asks before replacing an existing file and sets [request]. Returns false (and says why) when
     * the export should not start; the dialog then stays open with its options. A relative path is refused: it would
     * resolve against the IDE's working folder here and the sidecar's there, and the sidecar refuses it anyway. The stat
     * of the target is the only file access on the EDT.
     */
    internal fun tryExport(): Boolean {
        if (loadingAll) return false
        val text = pathField.text.trim()
        val path = try {
            Paths.get(text)
        } catch (e: InvalidPathException) {
            errorNote.text = visibleEscapes("Not a valid file path: ${e.reason}")
            errorNote.isVisible = true
            return false
        }
        if (text.isEmpty()) return false
        if (!path.isAbsolute) {
            errorNote.text = RELATIVE_PATH_NOTE
            errorNote.isVisible = true
            return false
        }
        val existing = Files.exists(path, LinkOption.NOFOLLOW_LINKS)
        if (existing && Files.isDirectory(path, LinkOption.NOFOLLOW_LINKS)) {
            errorNote.text = "The output path is a folder: choose a file."
            errorNote.isVisible = true
            return false
        }
        if (existing && !confirmOverwrite(text)) return false
        request = ExportRequest(format, currentOptions(), text, overwrite = existing)
        return true
    }

    override fun doOKAction() {
        if (tryExport()) super.doOKAction()
    }

    private fun showSaveChooser(current: String): String? {
        val currentPath = runCatching { Paths.get(current) }.getOrNull()
        val ext = defaultExtension(format)
        val descriptor = FileSaverDescriptor("Export Data", "Choose the file to write", ext)
        val dialog = FileChooserFactory.getInstance().createSaveFileDialog(descriptor, project)
        val dir = currentPath?.parent?.let { LocalFileSystem.getInstance().findFileByNioFile(it) }
        return dialog.save(dir, currentPath?.fileName?.toString())?.file?.path
    }

    companion object {
        const val PREVIEW_ROWS = 10
        const val PREVIEW_DEBOUNCE_MS = 300
        const val MAX_ROWS_PER_STATEMENT = 100_000

        /** Cap of one preview text, so ten huge cells cannot freeze the text area. */
        const val PREVIEW_MAX_BYTES = 256 * 1024
        private const val PREVIEW_COPY_LIMIT_TEXT = "16 MiB"

        /** The dialect note SQL exports start with, also shown in the dialog for the SQL formats. */
        const val SQL_DIALECT_NOTE =
            "SQL exports are standard SQL (ANSI quoting). MySQL and MariaDB need sql_mode ANSI_QUOTES,NO_BACKSLASH_ESCAPES " +
                "to read them; the file starts with the same note as a comment. A text value containing a NUL character cannot " +
                "be written to SQL and stops the export with an error. Dates and timestamps are standard SQL DATE '...' and " +
                "TIMESTAMP '...' literals, which SQLite and SQL Server do not accept; a timestamp is written in UTC to the " +
                "microsecond, without its zone."

        /** Shown when the output path is not absolute. */
        const val RELATIVE_PATH_NOTE = "Enter the full path of the output file (a relative path is not allowed), or use Browse..."

        fun formatLabel(f: ExportFormat): String = when (f) {
            ExportFormat.CSV -> "CSV"
            ExportFormat.JSON -> "JSON"
            ExportFormat.SQL_MULTI -> "SQL: multi-row INSERT"
            ExportFormat.SQL_SINGLE -> "SQL: one INSERT per row"
        }

        fun defaultExtension(f: ExportFormat): String = when (f) {
            ExportFormat.CSV -> "csv"
            ExportFormat.JSON -> "json"
            ExportFormat.SQL_MULTI, ExportFormat.SQL_SINGLE -> "sql"
        }

        /** `<stem of the source>.csv|json|sql` next to [sourcePath]. */
        fun defaultOutputPath(sourcePath: String, f: ExportFormat): String {
            val source: Path = runCatching { Paths.get(sourcePath) }.getOrNull() ?: return "export." + defaultExtension(f)
            val name = source.fileName?.toString() ?: "export"
            val stem = name.substringBeforeLast('.', name).ifEmpty { name }
            return source.resolveSibling("$stem.${defaultExtension(f)}").toString()
        }

        /** "Exporting N rows (filtered) of M in the file". M is the file's declared total, or the loaded rows (with "+" when capped) if unknown. */
        fun headingText(info: OpenInfo, filtered: Boolean): String {
            val nf = NumberFormat.getIntegerInstance(Locale.US)
            val n = if (filtered) info.matched else info.loaded
            val total = when {
                info.rows != null -> nf.format(info.rows)
                info.capped -> nf.format(info.loaded) + "+"
                else -> nf.format(info.loaded)
            }
            return "Exporting ${nf.format(n)} ${if (n == 1L) "row" else "rows"}${if (filtered) " (filtered)" else ""} of $total in the file"
        }

        private fun textNote(text: String = ""): JBTextArea = JBTextArea(text).apply {
            isEditable = false
            lineWrap = true
            wrapStyleWord = true
            isOpaque = false
            border = null
            columns = 70
            isVisible = text.isNotEmpty()
        }
    }
}
