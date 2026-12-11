package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.application.PathManager
import com.intellij.openapi.diagnostic.Logger
import com.intellij.util.PathUtil
import java.io.IOException
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.zip.ZipFile

/**
 * Finds the sidecar executable.
 *
 * Override: system property `bdfv.sidecar.path` or env `BDFV_SIDECAR_PATH` (tests use it to point at the
 * debug build). Otherwise the binary bundled as `bin/<os>-<arch>/bdfv-sidecar[.exe]` (os: macos|linux|windows,
 * arch: x64|arm64) is extracted to `<IDE system dir>/bdfv/<plugin version>/`, marked executable, and an
 * identical existing copy (same SHA-256) is reused. Extraction writes a temp file then moves it atomically.
 */
internal object SidecarLocator {
    private val LOG = Logger.getInstance(SidecarLocator::class.java)

    @Volatile
    private var cached: Path? = null

    fun binaryPath(): Path {
        override()?.let { return it }
        cached?.takeIf { Files.isExecutable(it) }?.let { return it }
        synchronized(this) {
            cached?.takeIf { Files.isExecutable(it) }?.let { return it }
            return extract().also { cached = it }
        }
    }

    private fun override(): Path? {
        val v = System.getProperty("bdfv.sidecar.path")?.takeIf { it.isNotBlank() }
            ?: System.getenv("BDFV_SIDECAR_PATH")?.takeIf { it.isNotBlank() }
            ?: return null
        val p = Path.of(v)
        if (!Files.isRegularFile(p)) throw ViewerException(ErrorKind.IO, "Sidecar override does not exist: $p")
        return p
    }

    internal fun platformDir(): String {
        val osName = System.getProperty("os.name").lowercase()
        val os = when {
            osName.contains("mac") -> "macos"
            osName.contains("win") -> "windows"
            osName.contains("linux") || osName.contains("nix") -> "linux"
            else -> throw ViewerException(ErrorKind.IO, "Unsupported operating system: ${System.getProperty("os.name")}")
        }
        val arch = when (System.getProperty("os.arch").lowercase()) {
            "aarch64", "arm64" -> "arm64"
            "amd64", "x86_64", "x64" -> "x64"
            else -> throw ViewerException(ErrorKind.IO, "Unsupported CPU architecture: ${System.getProperty("os.arch")}")
        }
        return "$os-$arch"
    }

    private fun extract(): Path = extractBundled(
        pluginDir(),
        { SidecarLocator::class.java.classLoader.getResourceAsStream(it) },
        PathManager.getSystemDir().resolve("bdfv").resolve(pluginVersion() ?: "dev"),
    )

    /**
     * Finds the bundled binary for this platform in [pluginDir] (or, failing that, as a classpath resource opened by
     * [resource]) and installs it into [installDir]. Throws `ViewerException(ErrorKind.IO)` naming the bundled platforms when
     * this platform has none.
     */
    internal fun extractBundled(pluginDir: Path?, resource: (String) -> java.io.InputStream?, installDir: Path): Path {
        val platform = platformDir()
        val fileName = if (platform.startsWith("windows")) "bdfv-sidecar.exe" else "bdfv-sidecar"
        val relative = "bin/$platform/$fileName"
        // The build puts the binary in the plugin directory (bin/<os>-<arch>/); a classpath resource also works.
        val bytes = pluginDir?.resolve(relative)?.takeIf { Files.isRegularFile(it) }?.let { Files.readAllBytes(it) }
            ?: resource(relative)?.use { it.readBytes() }
            ?: throw ViewerException(
                ErrorKind.IO,
                "No bundled sidecar for $platform (missing $relative). Bundled platforms: ${bundledPlatforms(pluginDir)}. " +
                    "This platform is not supported by this build of the plugin.",
            )
        return install(bytes, installDir, fileName)
    }

    private fun ownJar(): Path = Path.of(PathUtil.getJarPathForClass(SidecarLocator::class.java))

    private fun pluginDir(): Path? = try {
        resolvePluginDir(ownJar())
    } catch (_: Exception) {
        null
    }

    private fun pluginVersion(): String? = try {
        readPluginVersion(ownJar())
    } catch (_: Exception) {
        null
    }

    /** The `<version>` the build wrote into `META-INF/plugin.xml` of [jar]; null when [jar] is not a jar or has none. */
    internal fun readPluginVersion(jar: Path): String? {
        if (!Files.isRegularFile(jar)) return null
        val xml = ZipFile(jar.toFile()).use { z ->
            val entry = z.getEntry("META-INF/plugin.xml") ?: return null
            z.getInputStream(entry).use { it.readBytes().toString(Charsets.UTF_8) }
        }
        return Regex("<version>\\s*([^<\\s]+)\\s*</version>").find(xml)?.groupValues?.get(1)
    }

    /**
     * The plugin directory for the jar holding this class: an installed plugin is `<plugin>/lib/<jar>`, so the
     * directory is two levels up. For anything else (for example a classes directory in a dev run) the jar's
     * parent is returned; the binary is then simply not found there and the classpath fallback applies.
     */
    internal fun resolvePluginDir(jarPath: Path): Path {
        val parent = jarPath.toAbsolutePath().parent ?: return jarPath
        return if (parent.fileName?.toString() == "lib") parent.parent ?: parent else parent
    }

    private fun bundledPlatforms(pluginPath: Path?): String = try {
        val bin = pluginPath?.resolve("bin")
        val names = if (bin != null && Files.isDirectory(bin)) {
            Files.list(bin).use { s -> s.map { it.fileName.toString() }.toList() }
        } else {
            emptyList()
        }
        names.sorted().joinToString().ifEmpty { "none" }
    } catch (_: Exception) {
        "unknown"
    }

    /**
     * Writes [bytes] to `dir/fileName` as an executable and returns the path. An existing identical file (SHA-256) is
     * reused untouched; a different one is replaced via a temp file and an atomic move ([move], a seam for tests). When
     * the replacement fails the old file is NOT used: its hash does not match the bundled bytes, so running it would
     * defeat the integrity check. The caller gets a typed io error instead.
     */
    internal fun install(
        bytes: ByteArray,
        dir: Path,
        fileName: String,
        move: (
            Path,
            Path,
        ) -> Unit = { from, to -> Files.move(from, to, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING) },
    ): Path {
        val target = dir.resolve(fileName)
        try {
            Files.createDirectories(dir)
            if (Files.isRegularFile(target) && sha256(Files.readAllBytes(target)).contentEquals(sha256(bytes))) {
                target.toFile().setExecutable(true)
                return target
            }
            val tmp = Files.createTempFile(dir, "bdfv-sidecar", ".tmp")
            try {
                Files.write(tmp, bytes)
                tmp.toFile().setExecutable(true)
                try {
                    move(tmp, target)
                } catch (e: IOException) {
                    LOG.warn("Could not replace the sidecar binary $target", e)
                    throw ViewerException(
                        ErrorKind.IO,
                        "Could not update the sidecar at $target: ${e.message}. The installed copy differs from the one bundled " +
                            "with this plugin and is not used. It may still be running (for example in another IDE window): " +
                            "close the other IDE windows and reopen the file.",
                        e,
                    )
                }
            } finally {
                Files.deleteIfExists(tmp)
            }
        } catch (e: IOException) {
            throw ViewerException(ErrorKind.IO, "Could not extract the sidecar to $dir: ${e.message}", e)
        }
        return target
    }

    private fun sha256(b: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(b)
}
