package com.github.rosetta.gradle

import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import org.apache.commons.compress.archivers.zip.ZipFile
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
 * Verifies the pinned cosmocc zip by SHA-256 and atomically unpacks it with POSIX file modes and
 * symlinks preserved. When `cosmocc.dir` is set in `local.properties`, links/records that override
 * without downloading or unpacking.
 */
abstract class PrepareCosmocc : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val archive: ConfigurableFileCollection

    @get:Input
    abstract val sha256: Property<String>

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
        val override = toolchain.get().cosmoccDir
        if (override != null) {
            destination.deleteRecursively()
            destination.mkdirs()
            stamp.writeText("root=${override.absolutePath}\nsha256=override\n")
            return
        }
        val zip = archive.singleFile
        val actual = sha256Of(zip)
        val expected = sha256.get()
        if (actual != expected) {
            throw GradleException("${zip.name} 的 SHA-256 为 $actual，期望 $expected")
        }
        val staging = File(destination.parentFile, "${destination.name}.staging")
        staging.deleteRecursively()
        staging.mkdirs()
        try {
            extractZip(zip, staging)
            destination.deleteRecursively()
            Files.move(staging.toPath(), destination.toPath(), StandardCopyOption.ATOMIC_MOVE)
        } finally {
            staging.deleteRecursively()
        }
        stamp.writeText("root=${destination.absolutePath}\nsha256=$actual\n")
    }

    private fun extractZip(zip: File, destination: File) {
        val rootPath = destination.canonicalFile.toPath()
        ZipFile.builder().setFile(zip).get().use { archive ->
            val entries = archive.entries
            while (entries.hasMoreElements()) {
                val entry = entries.nextElement()
                val target = resolveWithin(rootPath, entry.name)
                if (entry.isDirectory) {
                    Files.createDirectories(target)
                    continue
                }
                Files.createDirectories(target.parent)
                if (entry.isUnixSymlink) {
                    val linkTarget = archive.getUnixSymlink(entry)
                    Files.deleteIfExists(target)
                    Files.createSymbolicLink(target, Paths.get(linkTarget))
                    continue
                }
                archive.getInputStream(entry).use { input ->
                    Files.copy(input, target, StandardCopyOption.REPLACE_EXISTING)
                }
                val executable = (entry.unixMode and 0b001_001_001) != 0 ||
                    entry.name.startsWith("bin/")
                target.toFile().setExecutable(executable, false)
            }
        }
    }

    private fun resolveWithin(root: Path, relative: String): Path {
        val resolved = root.resolve(relative).normalize()
        if (!resolved.startsWith(root)) {
            throw GradleException("cosmocc 归档包含非法路径：$relative")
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
        /** Reads the resolved cosmocc root recorded in [stampFile]. */
        fun resolveRootFromStamp(stampFile: File): File {
            val line = stampFile.readLines().firstOrNull { it.startsWith("root=") }
                ?: throw GradleException("无效的 cosmocc stamp：$stampFile")
            return File(line.removePrefix("root=").trim())
        }
    }
}
