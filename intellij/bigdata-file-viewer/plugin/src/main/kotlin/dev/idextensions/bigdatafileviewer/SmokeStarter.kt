package dev.idextensions.bigdatafileviewer

import com.intellij.ide.impl.OpenProjectTask
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ex.ApplicationManagerEx
import com.intellij.openapi.diagnostic.Logger
import com.intellij.openapi.project.ex.ProjectManagerEx
import com.intellij.openapi.vfs.LocalFileSystem
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import java.nio.file.Files
import java.nio.file.Path

/**
 * Developer and CI command, not a user feature: `idea bdfv-smoke <file>` opens [file] in a real (headless) IDE with the
 * real editor (created by [BigDataEditorProvider]), waits for the grid and prints one line, then exits the IDE.
 *
 * With a second argument, a directory, it then filters the first column of the file (`between 2 and 4`, meant for the
 * flat fixtures) and exports the filtered view once per format into that directory through the editor's real export path
 * (`smoke.csv`, `smoke.json`, `smoke-multi.sql`, `smoke-single.sql`), printing `BDFV-SMOKE FILTER matched=<n> loaded=<n>`
 * and `BDFV-SMOKE EXPORT <format> done`; `scripts/e2e-smoke.sh` checks the files.
 *
 * `BDFV-SMOKE OK rows=<n> columns=<n> ...` on success, `BDFV-SMOKE FAIL <reason>` otherwise (exit code 1). The line also
 * goes to idea.log. `scripts/e2e-smoke.sh` drives it through `./gradlew runIde`. The `ApplicationStarter` itself is the
 * Java class [SmokeStarterEntry]: a Kotlin class implementing that interface gets compiler-generated bridges to every
 * default method of the build it was compiled against, which older IDE builds lack (found by verifyPlugin against the
 * first 2026.2 build).
 */
internal object SmokeStarter {
    private val log = Logger.getInstance(SmokeStarter::class.java)

    /** Runs the smoke on the calling (non-EDT) thread until the IDE exits. */
    @JvmStatic
    fun main(args: List<String>) = runBlocking { start(args) }

    private suspend fun start(args: List<String>) {
        val code = try {
            run(args)
        } catch (e: Throwable) {
            report("FAIL ${e.javaClass.simpleName}: ${e.message} at ${e.stackTrace.take(4).joinToString(" <- ")}")
            log.warn("smoke failed", e)
            1
        }
        ApplicationManagerEx.getApplicationEx().exit(true, true)
        // exit() returns before the shutdown completes; make the code reach the shell either way.
        Runtime.getRuntime().halt(code)
    }

    private suspend fun run(args: List<String>): Int {
        val path = args.getOrNull(1)?.let { Path.of(it) } ?: return fail("usage: bdfv-smoke <file>")
        if (!Files.isRegularFile(path)) return fail("no such file: $path")
        val projectDir = Files.createTempDirectory("bdfv-smoke-project")
        val project = ProjectManagerEx.getInstanceEx().openProjectAsync(projectDir, OpenProjectTask())
            ?: return fail("could not open a project")
        val file = LocalFileSystem.getInstance().refreshAndFindFileByNioFile(path) ?: return fail("not found in the VFS: $path")
        var editor: BigDataEditor? = null
        withContext(Dispatchers.EDT) {
            // A headless IDE installs the test editor manager (text editors only), so the provider is used directly.
            // The tab handling is covered by the FileEditorManager based tests.
            editor = BigDataEditorProvider().createEditor(project, file) as BigDataEditor
        }
        val e = editor ?: return fail("the Bigdata File Viewer editor did not open for $path")
        val deadline = System.nanoTime() + 60_000_000_000L
        while (System.nanoTime() < deadline) {
            var line: String? = null
            withContext(Dispatchers.EDT) {
                val g = e.grid
                val panel = e.errorPanel
                when {
                    panel != null -> line = "FAIL error panel ${panel.kind.wire}: ${panel.message}"

                    g != null && g.model.rowCount >= 0 -> {
                        val m = g.model
                        if (m.rowCount > 0) m.getValueAt(0, 0)
                        if (m.rowCount == 0 || m.isRowLoaded(0)) {
                            line = "OK rows=${m.rowCount} columns=${m.columnCount} status='${e.statusBar?.summary()}'"
                        }
                    }
                }
            }
            line?.let {
                report(it)
                if (!it.startsWith("OK")) return 1
                val outDir = args.getOrNull(2)?.let { d -> Path.of(d) } ?: return 0
                return filterAndExport(e, outDir)
            }
            delay(100)
        }
        return fail("timed out waiting for the grid")
    }

    /** Filters on the EDT, waits for the editor to be idle again, then exports the filtered view in every format. */
    private suspend fun filterAndExport(e: BigDataEditor, outDir: Path): Int {
        Files.createDirectories(outDir)
        val column = e.grid?.model?.getColumnName(0) ?: return fail("no grid for the filter")
        val filter = ColumnFilter(column, FilterOp.BETWEEN, "2", "4")
        withContext(Dispatchers.EDT) { e.applyFilter(FilterState(mapOf(0 to filter))) }
        if (!awaitIdle(e)) return fail("timed out waiting for the filter")
        val matched = withContext(Dispatchers.EDT) { e.grid?.model?.matchedRows }
        val loaded = withContext(Dispatchers.EDT) { e.statusBar?.summary() }
        report("FILTER matched=$matched status='$loaded'")
        val outputs = listOf(
            ExportFormat.CSV to "smoke.csv",
            ExportFormat.JSON to "smoke.json",
            ExportFormat.SQL_MULTI to "smoke-multi.sql",
            ExportFormat.SQL_SINGLE to "smoke-single.sql",
        )
        for ((format, name) in outputs) {
            val request = ExportRequest(format, ExportOptions(tableName = "smoke"), outDir.resolve(name).toString(), overwrite = true)
            withContext(Dispatchers.EDT) { e.startExport(request) }
            if (!awaitIdle(e)) return fail("timed out waiting for the ${format.wire} export")
            if (!Files.isRegularFile(outDir.resolve(name))) return fail("the ${format.wire} export wrote no file $name")
            report("EXPORT ${format.wire} done")
        }
        return 0
    }

    /** True once the editor is not busy (a task started just before may need a moment to set the flag, so wait for it). */
    private suspend fun awaitIdle(e: BigDataEditor): Boolean {
        delay(300)
        val deadline = System.nanoTime() + 60_000_000_000L
        while (System.nanoTime() < deadline) {
            if (!withContext(Dispatchers.EDT) { e.isBusy }) return true
            delay(100)
        }
        return false
    }

    private fun fail(reason: String): Int {
        report("FAIL $reason")
        return 1
    }

    private fun report(text: String) {
        val line = "BDFV-SMOKE $text"
        log.info(line)
        println(line)
    }
}
