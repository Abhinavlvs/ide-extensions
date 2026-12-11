package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase
import java.nio.file.Files
import java.nio.file.Path

class SidecarLocatorTest : TestCase() {
    private lateinit var root: Path

    override fun setUp() {
        super.setUp()
        root = Files.createTempDirectory("bdfv-locator")
    }

    override fun tearDown() {
        try {
            root.toFile().deleteRecursively()
        } finally {
            super.tearDown()
        }
    }

    fun `test jar_under_lib_resolves_to_plugin_dir_holding_the_binary`() {
        val plugin = root.resolve("Bigdata File Viewer")
        val jar = plugin.resolve("lib/x.jar")
        val binary = plugin.resolve("bin/macos-arm64/bdfv-sidecar")
        Files.createDirectories(jar.parent)
        Files.createDirectories(binary.parent)
        Files.write(jar, byteArrayOf(1))
        Files.write(binary, byteArrayOf(2))

        val dir = SidecarLocator.resolvePluginDir(jar)

        assertEquals(plugin, dir)
        assertTrue(Files.isRegularFile(dir.resolve("bin/macos-arm64/bdfv-sidecar")))
    }

    fun `test jar_not_under_lib_resolves_to_its_parent`() {
        val jar = root.resolve("classes/x.jar")
        Files.createDirectories(jar.parent)
        Files.write(jar, byteArrayOf(1))

        val dir = SidecarLocator.resolvePluginDir(jar)

        assertEquals(jar.parent, dir)
        assertFalse(Files.exists(dir.resolve("bin")))
    }

    fun `test plugin_version_is_read_from_the_jar_plugin_xml`() {
        val jar = root.resolve("lib/x.jar")
        Files.createDirectories(jar.parent)
        java.util.zip.ZipOutputStream(Files.newOutputStream(jar)).use { z ->
            z.putNextEntry(java.util.zip.ZipEntry("META-INF/plugin.xml"))
            z.write("<idea-plugin><id>a</id><version>1.2.3</version></idea-plugin>".toByteArray())
            z.closeEntry()
        }
        assertEquals("1.2.3", SidecarLocator.readPluginVersion(jar))
        assertNull(SidecarLocator.readPluginVersion(root.resolve("missing.jar")))
    }

    private fun withProps(vararg props: Pair<String, String?>, body: () -> Unit) {
        val old = props.map { it.first to System.getProperty(it.first) }
        try {
            props.forEach { (k, v) -> if (v == null) System.clearProperty(k) else System.setProperty(k, v) }
            body()
        } finally {
            old.forEach { (k, v) -> if (v == null) System.clearProperty(k) else System.setProperty(k, v) }
        }
    }

    private fun failure(body: () -> Unit): ViewerException {
        try {
            body()
        } catch (e: ViewerException) {
            return e
        }
        fail("expected ViewerException")
        throw IllegalStateException()
    }

    fun `test platform_dir_maps_every_supported_os_and_arch`() {
        val cases = listOf(
            Triple("Mac OS X", "aarch64", "macos-arm64"),
            Triple("Mac OS X", "x86_64", "macos-x64"),
            Triple("Linux", "amd64", "linux-x64"),
            Triple("Linux", "arm64", "linux-arm64"),
            Triple("Windows 11", "amd64", "windows-x64"),
        )
        for ((os, arch, expected) in cases) {
            withProps("os.name" to os, "os.arch" to arch) { assertEquals(expected, SidecarLocator.platformDir()) }
        }
    }

    fun `test platform_dir_rejects_unknown_os_and_arch`() {
        withProps("os.name" to "Plan 9", "os.arch" to "amd64") {
            assertEquals(ErrorKind.IO, failure { SidecarLocator.platformDir() }.kind)
        }
        withProps("os.name" to "Linux", "os.arch" to "riscv64") {
            assertTrue(failure { SidecarLocator.platformDir() }.message!!.contains("riscv64"))
        }
    }

    fun `test override_pointing_at_a_missing_file_is_an_io_error`() {
        withProps("bdfv.sidecar.path" to root.resolve("nope").toString()) {
            val e = failure { SidecarLocator.binaryPath() }
            assertEquals(ErrorKind.IO, e.kind)
            assertTrue(e.message!!.contains("nope"))
        }
    }

    fun `test blank_override_is_ignored`() {
        // Without a bundled binary on the test classpath the fallback ends in the typed "no bundled sidecar" error.
        if (System.getenv("BDFV_SIDECAR_PATH")?.isNotBlank() == true) return
        withProps("bdfv.sidecar.path" to "  ") {
            val e = failure { SidecarLocator.binaryPath() }
            assertEquals(ErrorKind.IO, e.kind)
            assertTrue(e.message!!.contains("No bundled sidecar"))
        }
    }

    fun `test extract_prefers_the_plugin_directory_over_the_classpath`() {
        withProps("os.name" to "Linux", "os.arch" to "amd64") {
            val plugin = root.resolve("plugin")
            Files.createDirectories(plugin.resolve("bin/linux-x64"))
            Files.write(plugin.resolve("bin/linux-x64/bdfv-sidecar"), "from-dir".toByteArray())
            val installed = SidecarLocator.extractBundled(plugin, { "from-classpath".byteInputStream() }, root.resolve("sys/1.0"))
            assertEquals("from-dir", Files.readString(installed))
            assertTrue(Files.isExecutable(installed))
        }
    }

    fun `test extract_falls_back_to_the_classpath_resource`() {
        withProps("os.name" to "Windows 11", "os.arch" to "amd64") {
            var asked: String? = null
            val installed = SidecarLocator.extractBundled(null, {
                asked = it
                "exe".byteInputStream()
            }, root.resolve("sys"))
            assertEquals("bin/windows-x64/bdfv-sidecar.exe", asked)
            assertEquals("bdfv-sidecar.exe", installed.fileName.toString())
        }
    }

    fun `test extract_without_a_binary_names_the_bundled_platforms`() {
        withProps("os.name" to "Linux", "os.arch" to "arm64") {
            val plugin = root.resolve("plugin")
            Files.createDirectories(plugin.resolve("bin/macos-arm64"))
            Files.createDirectories(plugin.resolve("bin/linux-x64"))
            val e = failure { SidecarLocator.extractBundled(plugin, { null }, root.resolve("sys")) }
            assertEquals(ErrorKind.IO, e.kind)
            assertTrue(e.message!!, e.message!!.contains("linux-arm64") && e.message!!.contains("linux-x64, macos-arm64"))
            val none = failure { SidecarLocator.extractBundled(null, { null }, root.resolve("sys")) }
            assertTrue(none.message!!.contains("Bundled platforms: none"))
        }
    }

    fun `test install_into_a_path_that_is_a_file_is_a_typed_io_error`() {
        val notADir = root.resolve("file")
        Files.write(notADir, byteArrayOf(1))
        val e = failure { SidecarLocator.install(byteArrayOf(2), notADir, "bdfv-sidecar") }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(e.message!!.contains("Could not extract the sidecar"))
    }

    fun `test a differing binary that cannot be replaced is never returned`() {
        val dir = root.resolve("locked")
        Files.createDirectories(dir)
        val old = dir.resolve("bdfv-sidecar")
        Files.write(old, "tampered".toByteArray())
        old.toFile().setExecutable(true)
        val e = failure {
            SidecarLocator.install("bundled".toByteArray(), dir, "bdfv-sidecar") { _, _ -> throw java.io.IOException("file is locked") }
        }
        assertEquals(ErrorKind.IO, e.kind)
        assertTrue(e.message!!, e.message!!.contains("is not used") && e.message!!.contains("file is locked"))
        assertTrue("the failure keeps its cause", e.cause is java.io.IOException)
        assertEquals("the old file is untouched", "tampered", Files.readString(old))
        assertEquals(
            "no temp file is left behind",
            listOf("bdfv-sidecar"),
            Files.list(dir).use { s ->
                s.map { it.fileName.toString() }.toList()
            },
        )
    }

    fun `test an identical binary is reused without a move`() {
        val dir = root.resolve("same")
        Files.createDirectories(dir)
        Files.write(dir.resolve("bdfv-sidecar"), "bundled".toByteArray())
        val p = SidecarLocator.install("bundled".toByteArray(), dir, "bdfv-sidecar") { _, _ -> fail("must not move") }
        assertEquals(dir.resolve("bdfv-sidecar"), p)
    }
}
