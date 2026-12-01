package com.github.rosetta.gradle

import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.Locale
import java.util.zip.GZIPInputStream
import javax.inject.Inject
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.OutputFile
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Verifies and unpacks the pinned vcpkg registry archive, then bootstraps the matching host
 * `vcpkg` binary via upstream's own `bootstrap-vcpkg` script (whose release tag and SHA-512 are
 * shipped inside the archive). Caches the bootstrapped binary under `Toolchain.vcpkgDownloads`.
 * When `vcpkg.root` is set in `local.properties`, records that override instead.
 */
abstract class PrepareVcpkg : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val registryArchive: ConfigurableFileCollection

    @get:Input
    abstract val registrySha256: Property<String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:OutputFile
    abstract val stampFile: RegularFileProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
    }

    @TaskAction
    fun prepare() {
        val destination = outputDirectory.get().asFile
        val stamp = stampFile.get().asFile
        stamp.parentFile.mkdirs()
        val tools = toolchain.get()
        val override = tools.vcpkgRoot
        if (override != null) {
            destination.deleteRecursively()
            destination.mkdirs()
            stamp.writeText("root=${override.absolutePath}\nregistry=override\n")
            return
        }

        val archiveFile = registryArchive.singleFile
        val actualRegistry = sha256Of(archiveFile)
        if (actualRegistry != registrySha256.get()) {
            throw GradleException(
                "${archiveFile.name} 的 SHA-256 为 $actualRegistry，期望 ${registrySha256.get()}",
            )
        }

        val staging = File(destination.parentFile, "${destination.name}.staging")
        staging.deleteRecursively()
        staging.mkdirs()
        try {
            extractStrippedTarGz(archiveFile, staging)
            File(staging, ".vcpkg-root").writeText("")
            File(staging, "vcpkg.disable-metrics").writeText("")
            ensureToolBinary(staging, tools)
            makePkgConfigCheckOptional(staging)
            destination.deleteRecursively()
            Files.move(staging.toPath(), destination.toPath(), StandardCopyOption.ATOMIC_MOVE)
        } finally {
            staging.deleteRecursively()
        }
        stamp.writeText("root=${destination.absolutePath}\nregistry=$actualRegistry\n")
    }

    private fun ensureToolBinary(staging: File, tools: Toolchain) {
        val isWindows = File.separatorChar == '\\'
        val targetName = if (isWindows) "vcpkg.exe" else "vcpkg"
        val targetTool = File(staging, targetName)
        val tag = readToolReleaseTag(staging)
        val hostKey = "${osKey()}-${archKey()}"
        val cachedTool = tools.vcpkgDownloads.resolve("vcpkg-tool/$tag/$hostKey/$targetName")
        if (cachedTool.isFile && cachedTool.length() > 0L) {
            Files.copy(
                cachedTool.toPath(),
                targetTool.toPath(),
                StandardCopyOption.REPLACE_EXISTING,
            )
            targetTool.setExecutable(true, false)
            return
        }

        tools.vcpkgDownloads.mkdirs()
        execOperations.exec {
            workingDir = staging
            environment("VCPKG_DISABLE_METRICS", "1")
            environment("VCPKG_DOWNLOADS", tools.vcpkgDownloads.absolutePath)
            if (isWindows) {
                commandLine("cmd", "/c", "bootstrap-vcpkg.bat", "-disableMetrics")
            } else {
                File(staging, "bootstrap-vcpkg.sh").setExecutable(true, false)
                File(staging, "scripts/bootstrap.sh").setExecutable(true, false)
                commandLine(
                    "/bin/sh",
                    "./bootstrap-vcpkg.sh",
                    "-disableMetrics",
                    "-skipDependencyChecks",
                )
            }
        }
        if (!targetTool.isFile) {
            throw GradleException("bootstrap-vcpkg 未生成可执行文件：$targetTool")
        }
        targetTool.setExecutable(true, false)
        cachedTool.parentFile.mkdirs()
        val cacheTemp = File(cachedTool.parentFile, "${cachedTool.name}.tmp")
        Files.copy(targetTool.toPath(), cacheTemp.toPath(), StandardCopyOption.REPLACE_EXISTING)
        Files.move(
            cacheTemp.toPath(),
            cachedTool.toPath(),
            StandardCopyOption.REPLACE_EXISTING,
            StandardCopyOption.ATOMIC_MOVE,
        )
    }

    private fun readToolReleaseTag(vcpkgRoot: File): String {
        val metadata = File(vcpkgRoot, "scripts/vcpkg-tool-metadata.txt")
        if (!metadata.isFile) {
            throw GradleException("vcpkg 归档缺少 scripts/vcpkg-tool-metadata.txt")
        }
        val tag = metadata.readLines()
            .firstOrNull { it.startsWith("VCPKG_TOOL_RELEASE_TAG=") }
            ?.removePrefix("VCPKG_TOOL_RELEASE_TAG=")
            ?.trim()
        if (tag.isNullOrEmpty()) {
            throw GradleException("scripts/vcpkg-tool-metadata.txt 缺少 VCPKG_TOOL_RELEASE_TAG")
        }
        return tag
    }

    private fun osKey(): String {
        val name = System.getProperty("os.name").lowercase(Locale.ROOT)
        return when {
            name.contains("mac") -> "macos"
            name.contains("windows") -> "windows"
            else -> "linux"
        }
    }

    private fun archKey(): String = System.getProperty("os.arch").lowercase(Locale.ROOT)

    private fun makePkgConfigCheckOptional(vcpkgRoot: File) {
        val script = File(vcpkgRoot, "scripts/cmake/vcpkg_fixup_pkgconfig.cmake")
        val content = script.readText()
        val marker =
            "if(NOT arg_SKIP_CHECK) # The check can only run after all files have been corrected!"
        if (!content.contains(marker)) {
            throw GradleException("vcpkg_fixup_pkgconfig.cmake 缺少预期标记，请检查 vcpkg 版本升级")
        }
        // On non-Windows hosts without Homebrew/system pkg-config, skip only the post-install .pc
        // lint check while keeping .pc rewriting intact and never faking PKG_CONFIG for configure.
        val replacement = listOf(
            "if(NOT arg_SKIP_CHECK)",
            "    set(_rosetta_run_pc_check TRUE)",
            "    if(NOT CMAKE_HOST_WIN32 AND NOT DEFINED \"ENV{PKG_CONFIG}\")",
            "        find_program(_rosetta_host_pc NAMES pkg-config pkgconf",
            "            PATHS /opt/homebrew/bin /usr/local/bin /usr/bin)",
            "        if(NOT _rosetta_host_pc)",
            "            set(_rosetta_run_pc_check FALSE)",
            "        endif()",
            "    endif()",
            "endif()",
            "if(NOT arg_SKIP_CHECK AND _rosetta_run_pc_check)",
        ).joinToString("\n")
        script.writeText(content.replace(marker, replacement))
    }

    private fun extractStrippedTarGz(archive: File, destination: File) {
        val rootPath = destination.canonicalFile.toPath()
        TarArchiveInputStream(GZIPInputStream(archive.inputStream().buffered())).use { tar ->
            while (true) {
                val entry = tar.nextEntry ?: break
                val stripped = entry.name.substringAfter('/', missingDelimiterValue = "")
                if (stripped.isEmpty()) continue
                val target = resolveWithin(rootPath, stripped)
                if (entry.isDirectory) {
                    Files.createDirectories(target)
                    continue
                }
                if (!entry.isFile) continue
                Files.createDirectories(target.parent)
                target.toFile().outputStream().use { tar.copyTo(it) }
                target.toFile().setExecutable((entry.mode and 0b001_001_001) != 0, false)
            }
        }
    }

    private fun resolveWithin(root: Path, relative: String): Path {
        val resolved = root.resolve(relative).normalize()
        if (!resolved.startsWith(root)) {
            throw GradleException("vcpkg 归档包含非法路径：$relative")
        }
        return resolved
    }

    private fun sha256Of(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(64 * 1024)
        file.inputStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    companion object {
        /** Reads the resolved VCPKG_ROOT recorded in [stampFile]. */
        fun resolveRootFromStamp(stampFile: File): File {
            val line = stampFile.readLines().firstOrNull { it.startsWith("root=") }
                ?: throw GradleException("无效的 vcpkg stamp：$stampFile")
            return File(line.removePrefix("root=").trim())
        }
    }
}
