import org.jetbrains.intellij.platform.gradle.IntelliJPlatformType
import org.jetbrains.intellij.platform.gradle.TestFrameworkType
import org.jetbrains.intellij.platform.gradle.tasks.VerifyPluginTask
import java.nio.file.Files
import java.time.Duration
import java.util.zip.ZipFile
import java.util.zip.ZipInputStream

plugins {
    jacoco
    id("org.jetbrains.kotlin.jvm")
    id("org.jetbrains.intellij.platform")
    id("com.diffplug.spotless") version "8.12.0"
}

// The IDE ships slf4j-api. A second copy inside the plugin makes the IDE's own
// slf4j provider fail with "JULServiceProvider not a subtype" at runtime.
configurations.runtimeClasspath {
    exclude(group = "org.slf4j", module = "slf4j-api")
}

dependencies {
    implementation("org.apache.arrow:arrow-vector:20.0.0")
    runtimeOnly("org.apache.arrow:arrow-memory-unsafe:20.0.0")
    testImplementation("junit:junit:4.13.2")

    intellijPlatform {
        intellijIdea(providers.gradleProperty("platformVersion"))
        testFramework(TestFrameworkType.Platform)
    }
}

intellijPlatform {
    pluginConfiguration {
        ideaVersion {
            sinceBuild = providers.gradleProperty("pluginSinceBuild")
            untilBuild = provider { null }
        }
    }
    // verifyPlugin matrix (docs/testing.md): the pinned IDE, the oldest build the plugin claims (sinceBuild 262 is the
    // first 2026.2 release), the newest 2026.2 release and a non-IntelliJ-IDEA IDE (PyCharm) to back the claim that the
    // plugin only needs com.intellij.modules.platform.
    pluginVerification {
        // Experimental and internal API usages fail the build (the default fails on compatibility problems only):
        // untilBuild is open, so such an API could change under the plugin in any later IDE.
        failureLevel = listOf(
            VerifyPluginTask.FailureLevel.COMPATIBILITY_PROBLEMS,
            VerifyPluginTask.FailureLevel.INVALID_PLUGIN,
            VerifyPluginTask.FailureLevel.INTERNAL_API_USAGES,
            VerifyPluginTask.FailureLevel.EXPERIMENTAL_API_USAGES,
        )
        ides {
            create(IntelliJPlatformType.IntellijIdea, providers.gradleProperty("platformVersion"))
            create(IntelliJPlatformType.IntellijIdea, providers.gradleProperty("verifyOldestVersion"))
            create(IntelliJPlatformType.IntellijIdea, providers.gradleProperty("verifyNewestVersion"))
            create(IntelliJPlatformType.PyCharm, providers.gradleProperty("verifyPyCharmVersion"))
        }
    }
}

// ---- Kotlin format and lint (ktlint through Spotless) ---------------------------------------------
// Style: 4 spaces, 140 columns, ktlint intellij_idea code style (set below). ./gradlew spotlessCheck verifies,
// ./gradlew spotlessApply fixes. CI runs spotlessCheck.
// What CI enforces is stated here, because an experiment showed Spotless's ktlint does not pick these keys up from the
// repository .editorconfig (changing indent_size or ktlint_code_style there did not change the result). The same values
// are in the root .editorconfig for the IDE's Reformat Code; keep the two in step. (Checked: indent_size = 2 in this block makes spotlessCheck fail.)
val ktlintStyle = mapOf(
    "ktlint_code_style" to "intellij_idea",
    "indent_size" to "4",
    "max_line_length" to "140",
    "ij_kotlin_allow_trailing_comma" to "true",
    "ij_kotlin_allow_trailing_comma_on_call_site" to "true",
)
spotless {
    kotlin {
        target("src/**/*.kt")
        // Test names are sentences in backticks.
        ktlint("1.8.0").editorConfigOverride(ktlintStyle + mapOf("ktlint_standard_function-naming" to "disabled"))
    }
    kotlinGradle {
        target("*.gradle.kts")
        ktlint("1.8.0").editorConfigOverride(ktlintStyle)
    }
}

// ---- Rust sidecar wiring -------------------------------------------------------------------

val sidecarDir = layout.projectDirectory.dir("../sidecar").asFile
val hostOs = System.getProperty("os.name").lowercase().let {
    when {
        it.contains("mac") -> "macos"
        it.contains("win") -> "windows"
        else -> "linux"
    }
}
val hostArch = System.getProperty("os.arch").lowercase().let {
    if (it == "aarch64" || it == "arm64") "arm64" else "x64"
}
val exeSuffix = if (hostOs == "windows") ".exe" else ""
val sidecarBinName = "bdfv-sidecar$exeSuffix"

// cargo from PATH, falling back to ~/.cargo/bin. Null when absent: tasks needing it fail with a clear message.
val cargoExecutable: String? = run {
    val name = "cargo$exeSuffix"
    val dirs = (System.getenv("PATH") ?: "").split(File.pathSeparator).filter { it.isNotEmpty() } +
        File(System.getProperty("user.home"), ".cargo/bin").path
    dirs.map { File(it, name) }.firstOrNull { it.isFile }?.path
}
val cargoMissingMessage = "cargo was not found on PATH or in ~/.cargo/bin. Install Rust (https://rustup.rs) " +
    "to build the sidecar; it is required for tests, runIde and buildPlugin."

val generatedSidecarResources = layout.buildDirectory.dir("generated/sidecar-resources")
val sidecarSources = fileTree(sidecarDir) {
    include("src/**", "Cargo.toml", "Cargo.lock")
}

// Debug build, used by tests through the bdfv.sidecar.path system property.
val buildSidecarDebug = tasks.register<Exec>("buildSidecarDebug") {
    group = "build"
    description = "Builds the Rust sidecar (debug) for tests."
    workingDir = sidecarDir
    commandLine(cargoExecutable ?: "cargo", "build")
    inputs.files(sidecarSources)
    outputs.file(File(sidecarDir, "target/debug/$sidecarBinName"))
    val cargo = cargoExecutable
    val missingMessage = cargoMissingMessage
    doFirst { if (cargo == null) throw GradleException(missingMessage) }
}

// Release build into build/generated/sidecar-bundle/bin/<os>-<arch>/ for the current platform. Only the plugin
// sandbox (and so buildPlugin and runIde) picks it up; it is not on the test runtime classpath.
val sidecarBundle = layout.buildDirectory.dir("generated/sidecar-bundle")
val bundledPlatform = "$hostOs-$hostArch"
val buildSidecar = tasks.register<Exec>("buildSidecar") {
    group = "build"
    description = "Builds the Rust sidecar (release) for the current platform, to be bundled into the plugin."
    workingDir = sidecarDir
    commandLine(cargoExecutable ?: "cargo", "build", "--release")
    val built = File(sidecarDir, "target/release/$sidecarBinName")
    val dest = sidecarBundle.map { it.file("bin/$bundledPlatform/$sidecarBinName").asFile }
    inputs.files(sidecarSources)
    outputs.file(dest)
    val cargo = cargoExecutable
    val missingMessage = cargoMissingMessage
    val platform = bundledPlatform
    doFirst { if (cargo == null) throw GradleException(missingMessage) }
    doLast {
        val target = dest.get()
        target.parentFile.mkdirs()
        built.copyTo(target, overwrite = true)
        target.setExecutable(true)
        logger.lifecycle("Bundling the sidecar for $platform only")
    }
}

// ---- Multi-platform bundle -------------------------------------------------------------------
// Without -PsidecarBinariesDir the zip holds the build host's sidecar only (local development).
// With -PsidecarBinariesDir=<dir> the build bundles <dir>/bin/<os>-<arch>/bdfv-sidecar[.exe] for all five
// release platforms and does not run cargo; CI assembles <dir> from the per-platform build artifacts.
val releasePlatforms = listOf("macos-arm64", "macos-x64", "linux-x64", "linux-arm64", "windows-x64")
val prebuiltBinariesDir: File? = providers.gradleProperty("sidecarBinariesDir").orNull
    ?.let { layout.projectDirectory.dir(it).asFile }

val verifySidecarBundle = tasks.register("verifySidecarBundle") {
    group = "verification"
    description = "Fails unless -PsidecarBinariesDir holds a sidecar for every release platform, executable on Unix."
    val dir = prebuiltBinariesDir
    val platforms = releasePlatforms
    if (dir != null) inputs.dir(dir)
    doLast {
        if (dir == null) {
            throw GradleException("verifySidecarBundle needs -PsidecarBinariesDir=<dir> with bin/<os>-<arch>/ trees.")
        }
        // True when the file has an execute bit. On a Windows build host the POSIX view is unavailable: skipped.
        fun hasExecuteBit(f: File): Boolean = try {
            Files.getPosixFilePermissions(f.toPath()).any { it.name.endsWith("_EXECUTE") }
        } catch (e: UnsupportedOperationException) {
            true
        }
        val problems = mutableListOf<String>()
        for (platform in platforms) {
            val windows = platform.startsWith("windows")
            val binary = File(dir, "bin/$platform/bdfv-sidecar${if (windows) ".exe" else ""}")
            when {
                !binary.isFile -> problems += "missing: ${binary.path}"
                binary.length() == 0L -> problems += "empty: ${binary.path}"
                !windows && !hasExecuteBit(binary) -> problems += "not executable (chmod +x): ${binary.path}"
            }
        }
        if (problems.isNotEmpty()) {
            throw GradleException("Sidecar bundle in ${dir.path} is incomplete:\n  " + problems.joinToString("\n  "))
        }
        logger.lifecycle("Sidecar bundle verified for: ${platforms.joinToString(", ")}")
    }
}

// prepareSandbox (used by buildPlugin) and prepareSandbox_runIde (used by runIde) are separate tasks of the same type, so
// configure all of them; the test sandbox is skipped because tests use the debug sidecar through bdfv.sidecar.path.
// Licence files that ship in the plugin directory (next to lib/ and bin/): the project's MIT text and the third-party
// notices and licence texts (regenerate with scripts/gen-third-party.sh).
val licenseFiles = listOf("../../../LICENSE", "../THIRD_PARTY_NOTICES.md", "../THIRD_PARTY_LICENSES.txt")
tasks.withType<org.jetbrains.intellij.platform.gradle.tasks.PrepareSandboxTask>().configureEach {
    if (name.contains("Test")) return@configureEach
    from(licenseFiles.map { layout.projectDirectory.file(it) }) { into(pluginName) }
    if (prebuiltBinariesDir != null) {
        dependsOn(verifySidecarBundle)
        from(File(prebuiltBinariesDir, "bin")) {
            into(pluginName.map { "$it/bin" })
            filePermissions { unix("rwxr-xr-x") }
        }
    } else {
        dependsOn(buildSidecar)
        from(sidecarBundle.map { it.dir("bin") }) {
            into(pluginName.map { "$it/bin" })
            filePermissions { unix("rwxr-xr-x") }
        }
    }
}
tasks.buildPlugin {
    val platform = bundledPlatform
    val prebuilt = prebuiltBinariesDir != null
    val platforms = releasePlatforms
    val zip = archiveFile
    // The zip step does not carry the sandbox file modes over; mark the sidecars executable inside the archive.
    eachFile {
        if (name.startsWith("bdfv-sidecar")) {
            permissions { unix("rwxr-xr-x") }
        }
    }
    if (!prebuilt) dependsOn(buildSidecar)
    doLast {
        if (!prebuilt) {
            logger.lifecycle("This plugin zip contains the sidecar for $platform only")
            return@doLast
        }
        // Defense in depth: check the zip itself, not only the staging directory.
        val names = ZipFile(zip.get().asFile).use { z -> z.entries().asSequence().map { it.name }.toList() }
        val missing = platforms.filter { p ->
            val exe = if (p.startsWith("windows")) ".exe" else ""
            names.none { it.endsWith("/bin/$p/bdfv-sidecar$exe") }
        }
        if (missing.isNotEmpty()) throw GradleException("Plugin zip lacks the sidecar for: $missing")
        logger.lifecycle("This plugin zip contains the sidecar for ${platforms.joinToString(", ")}")
    }
}

tasks.test {
    // A stall fails the build instead of burning a CI runner for hours.
    timeout = Duration.ofMinutes(20)
    dependsOn(buildSidecarDebug)
    val debugBinary = File(sidecarDir, "target/debug/$sidecarBinName").path
    systemProperty("bdfv.sidecar.path", debugBinary)
    // Opt-in large-file check (LargeFileTest); see docs/large-files.md.
    // Without the flag the class is excluded, so it never shows up as a passing test that did not run.
    if (System.getProperty("bdfv.large") != "true") filter { excludeTestsMatching("*LargeFileTest") }
    listOf("bdfv.large", "bdfv.large.file").forEach { key -> System.getProperty(key)?.let { systemProperty(key, it) } }
}

// ---- Coverage (JaCoCo) -------------------------------------------------------------------------
// ./gradlew test jacocoTestReport -> build/reports/jacoco/test/html/index.html and jacocoTestReport.xml.
// jacocoNonUiCoverage fails below 80% line coverage for the non-UI logic listed in docs/testing.md.
jacoco { toolVersion = "0.8.13" }

tasks.test {
    extensions.configure<JacocoTaskExtension> {
        // The platform test classloader defines classes without a code source; JDK internals cannot be instrumented.
        isIncludeNoLocationClasses = true
        excludes = listOf("jdk.internal.*")
    }
}

tasks.jacocoTestReport {
    dependsOn(tasks.test)
    reports {
        xml.required = true
        html.required = true
    }
}

tasks.register<JacocoCoverageVerification>("jacocoNonUiCoverage") {
    group = "verification"
    description = "Fails when line coverage of the non-UI logic classes drops below 80%."
    dependsOn(tasks.test)
    executionData.setFrom(tasks.test.map { it.extensions.getByType<JacocoTaskExtension>().destinationFile!! })
    classDirectories.setFrom(tasks.jacocoTestReport.map { it.classDirectories })
    sourceDirectories.setFrom(tasks.jacocoTestReport.map { it.sourceDirectories })
    violationRules {
        listOf("PagedTableModel", "SortState", "SidecarClient", "ArrowFrameDecoder", "SidecarLocator").forEach { cls ->
            rule {
                element = "CLASS"
                includes = listOf("dev.idextensions.bigdatafileviewer.$cls", "dev.idextensions.bigdatafileviewer.$cls$*")
                limit {
                    counter = "LINE"
                    minimum = "0.80".toBigDecimal()
                }
            }
        }
    }
}

// ---- Headless smoke (scripts/e2e-smoke.sh) -----------------------------------------------------
// ./gradlew runIde -PbdfvSmokeFile=<file> starts the sandbox IDE headless, opens the file in the real editor,
// prints "BDFV-SMOKE OK rows=<n> ..." and exits. Without the property runIde starts the normal sandbox IDE.
// The command lives in a separate dev-only plugin (src/smoke/resources/META-INF/plugin.xml plus the SmokeStarter*
// classes). The distributable jar excludes those classes, smokeJar packs them, and only the runIde sandbox gets it.
val smokeClasses = "dev/idextensions/bigdatafileviewer/SmokeStarter*"
tasks.jar { exclude(smokeClasses) }
tasks.named<AbstractArchiveTask>("instrumentedJar") { exclude(smokeClasses) }

val smokeJar = tasks.register<Jar>("smokeJar") {
    description = "Dev-only plugin jar with the bdfv-smoke command (never bundled into the plugin zip)."
    archiveBaseName = "bdfv-smoke"
    destinationDirectory = layout.buildDirectory.dir("smoke")
    from(sourceSets.main.map { it.output.classesDirs }) { include(smokeClasses) }
    from("src/smoke/resources")
}

tasks.withType<org.jetbrains.intellij.platform.gradle.tasks.PrepareSandboxTask>().configureEach {
    if (name.endsWith("runIde") && providers.gradleProperty("bdfvSmokeFile").isPresent) {
        dependsOn(smokeJar)
        from(smokeJar) { into("bdfv-smoke/lib") }
    }
}

// Fails buildPlugin if the smoke command leaked into the distributable zip or a licence file is missing from it.
tasks.buildPlugin {
    val zip = archiveFile
    val required = listOf("LICENSE", "THIRD_PARTY_NOTICES.md", "THIRD_PARTY_LICENSES.txt")
    doLast {
        ZipFile(zip.get().asFile).use { z ->
            val names = z.entries().asSequence().map { it.name }.toList()
            val absent = required.filter { r -> names.none { it.count { c -> c == '/' } == 1 && it.endsWith("/$r") } }
            if (absent.isNotEmpty()) throw GradleException("The plugin zip lacks $absent in the plugin directory")
            logger.lifecycle("Licence files in the plugin zip: $required")
        }
        val offenders = mutableListOf<String>()
        ZipFile(zip.get().asFile).use { z ->
            z.entries().asSequence().filter { it.name.endsWith(".jar") }.forEach { jar ->
                val bytes = z.getInputStream(jar).readAllBytes()
                ZipInputStream(bytes.inputStream()).use { zi ->
                    generateSequence { zi.nextEntry }.forEach { e ->
                        if (e.name.contains("SmokeStarter")) offenders += "${jar.name}!${e.name}"
                        if (e.name == "META-INF/plugin.xml" && String(zi.readAllBytes()).contains("appStarter")) {
                            offenders += "${jar.name}!META-INF/plugin.xml declares an appStarter"
                        }
                    }
                }
            }
        }
        if (offenders.isNotEmpty()) throw GradleException("The plugin zip contains the dev-only smoke command: $offenders")
        logger.lifecycle("No smoke command in the plugin zip")
    }
}

tasks.runIde {
    providers.gradleProperty("bdfvSmokeFile").orNull?.let { file ->
        args("bdfv-smoke", file)
        providers.gradleProperty("bdfvSmokeOut").orNull?.let { args(it) } // filter and export into this directory
        jvmArgs("-Djava.awt.headless=true")
    }
}
