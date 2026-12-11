package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.Disposable
import com.intellij.openapi.components.ComponentManagerEx
import com.intellij.openapi.fileEditor.FileEditorManager
import com.intellij.openapi.fileEditor.impl.FileEditorManagerImpl
import com.intellij.openapi.project.Project
import com.intellij.openapi.project.ex.ProjectManagerEx
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.testFramework.PlatformTestUtil
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.concurrent.TimeUnit

/**
 * Closing a whole project while grid editors are open: the sidecar processes of every open editor must go away
 * (nothing is left running when the user closes a window). Uses a second, real project with the real editor manager.
 */
class ProjectCloseTest : BasePlatformTestCase() {
    private lateinit var root: Path
    private var second: Project? = null
    private val scratch: Disposable by lazy { Disposer.newDisposable("bdfv-project-close") }

    override fun setUp() {
        super.setUp()
        root = Files.createTempDirectory("bdfv-project-close")
    }

    override fun tearDown() {
        try {
            second?.takeIf { !it.isDisposed }?.let { ProjectManagerEx.getInstanceEx().forceCloseProject(it) }
            Disposer.dispose(scratch)
            root.toFile().deleteRecursively()
        } finally {
            super.tearDown()
        }
    }

    private fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(60)
        while (true) {
            PlatformTestUtil.dispatchAllEventsInIdeEventQueue()
            if (condition()) return
            if (System.nanoTime() > deadline) fail("timed out waiting for: $what")
            Thread.sleep(5)
        }
    }

    fun `test closing_a_project_with_open_grid_editors_stops_every_sidecar`() {
        val projectDir = Files.createDirectories(root.resolve("proj"))
        val p = PlatformTestUtil.loadAndOpenProject(projectDir, scratch)
        second = p
        // The test project gets a stub editor manager; install the real one, as FileEditorManagerTestCase does.
        val manager = FileEditorManagerImpl(p, (p as ComponentManagerEx).getCoroutineScope())
        Class.forName("com.intellij.testFramework.ServiceContainerUtil")
            .getMethod(
                "replaceService",
                com.intellij.openapi.components.ComponentManager::class.java,
                Class::class.java,
                Any::class.java,
                Disposable::class.java,
            )
            .invoke(null, p, FileEditorManager::class.java, manager, scratch)
        manager.initDockableContentFactory()
        // As the container does for the real service: the manager goes down with the project, taking its editors along.
        Disposer.register(p, manager)

        val clients = mutableListOf<SidecarClient>()
        for (name in listOf("flat.parquet", "types.avro", "nested.parquet")) {
            val target = root.resolve(name)
            Files.copy(Paths.get("..", "fixtures", name).toAbsolutePath().normalize(), target)
            val file = LocalFileSystem.getInstance().refreshAndFindFileByNioFile(target)!!
            manager.openFile(file, false)
            val editor = manager.getEditors(file).filterIsInstance<BigDataEditor>().single()
            waitUntil("grid for $name") { editor.grid != null }
            clients += editor.client!!
        }
        assertEquals(3, clients.size)
        assertTrue(clients.all { it.process.isAlive })

        ProjectManagerEx.getInstanceEx().forceCloseProject(p)
        waitUntil("every sidecar process gone after the project closed") { clients.none { it.process.isAlive } }
        assertTrue(p.isDisposed)
    }
}
