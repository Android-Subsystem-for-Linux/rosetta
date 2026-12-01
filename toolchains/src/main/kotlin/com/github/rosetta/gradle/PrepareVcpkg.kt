package com.github.rosetta.gradle

import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.zip.GZIPInputStream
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

/**
 * Verifies and unpacks the pinned vcpkg registry archive and host `vcpkg-tool` binary into a
 * self-contained VCPKG_ROOT without requiring Python or a manual vcpkg installation.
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

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val toolBinary: ConfigurableFileCollection

    @get:Input
    abstract val toolSha512: Property<String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:OutputFile
    abstract val stampFile: RegularFileProperty

    init {
        Toolchain.attach(this, toolchain)
    }

    @TaskAction
    fun prepare() {
        val destination = outputDirectory.get().asFile
        val stamp = stampFile.get().asFile
        stamp.parentFile.mkdirs()
        val override = toolchain.get().vcpkgRoot
        if (override != null) {
            destination.deleteRecursively()
            destination.mkdirs()
            stamp.writeText("root=${override.absolutePath}\nregistry=override\ntool=override\n")
            return
        }

        val archiveFile = registryArchive.singleFile
        val actualRegistry = digestOf(archiveFile, "SHA-256")
        if (actualRegistry != registrySha256.get()) {
            throw GradleException(
                "${archiveFile.name} 的 SHA-256 为 $actualRegistry，期望 ${registrySha256.get()}",
            )
        }
        val toolFile = toolBinary.singleFile
        val actualTool = digestOf(toolFile, "SHA-512")
        if (actualTool != toolSha512.get()) {
            throw GradleException(
                "${toolFile.name} 的 SHA-512 为 $actualTool，期望 ${toolSha512.get()}",
            )
        }

        val staging = File(destination.parentFile, "${destination.name}.staging")
        staging.deleteRecursively()
        staging.mkdirs()
        try {
            extractStrippedTarGz(archiveFile, staging)
            val targetName = if (File.separatorChar == '\\') "vcpkg.exe" else "vcpkg"
            val targetTool = File(staging, targetName)
            Files.copy(toolFile.toPath(), targetTool.toPath(), StandardCopyOption.REPLACE_EXISTING)
            targetTool.setExecutable(true, false)
            File(staging, ".vcpkg-root").writeText("")
            makePkgConfigCheckOptional(staging)
            destination.deleteRecursively()
            Files.move(staging.toPath(), destination.toPath(), StandardCopyOption.ATOMIC_MOVE)
        } finally {
            staging.deleteRecursively()
        }
        stamp.writeText(
            "root=${destination.absolutePath}\nregistry=$actualRegistry\ntool=$actualTool\n",
        )
    }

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

    private fun digestOf(file: File, algorithm: String): String {
        val digest = MessageDigest.getInstance(algorithm)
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
