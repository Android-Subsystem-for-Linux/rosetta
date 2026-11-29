package com.github.rosetta.gradle

import java.io.File
import java.security.MessageDigest
import org.apache.commons.compress.archivers.ar.ArArchiveInputStream
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.tukaani.xz.XZInputStream

/**
 * Extracts the shared AArch64 loader and base libraries from their pinned Debian packages into
 * `sysroot/lib/` and `sysroot/licenses/`, then writes a SHA256SUMS manifest of those files.
 * The payload root starts at `sysroot/`, so the resource staging task only adds the APK prefix.
 */
abstract class SysrootPayload : DefaultTask() {
    @get:InputFiles
    abstract val packages: ConfigurableFileCollection

    /** Package file name to its pinned SHA-256. */
    @get:Input
    abstract val sha256: MapProperty<String, String>

    /** `<package file>!<path in data.tar>` to the path under sysroot/. */
    @get:Input
    abstract val members: MapProperty<String, String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @TaskAction
    fun assemble() {
        val root = File(outputDirectory.get().asFile, "sysroot")
        root.deleteRecursively()
        root.mkdirs()
        for (deb in packages.files) extract(deb, root)
        val manifest = root.walkTopDown().filter { it.isFile }
            .map { it.relativeTo(root).invariantSeparatorsPath }.sorted()
            .joinToString("") { "${digest(File(root, it))}  $it\n" }
        File(root, "SHA256SUMS").writeText(manifest)
    }

    private fun extract(deb: File, root: File) {
        val expected =
            sha256.get()[deb.name] ?: throw GradleException("未固定 SHA-256 的包: ${deb.name}")
        if (digest(deb) != expected) throw GradleException("${deb.name} 的 SHA-256 不是 $expected")
        val wanted = members.get().filterKeys { it.startsWith("${deb.name}!") }
            .mapKeys { it.key.substringAfter('!') }.toMutableMap()
        ArArchiveInputStream(deb.inputStream().buffered()).use { ar ->
            while (true) {
                val entry = ar.nextEntry ?: break
                if (entry.name != "data.tar.xz") continue
                val tar = TarArchiveInputStream(XZInputStream(ar))
                while (true) {
                    val file = tar.nextEntry ?: break
                    val target = wanted.remove(file.name.removePrefix("./")) ?: continue
                    if (!file.isFile) throw GradleException("${deb.name}: ${file.name} 不是普通文件")
                    val output = File(root, target).apply { parentFile.mkdirs() }
                    output.outputStream().use { tar.copyTo(it) }
                    // The guest runtime publishes its loader and libraries executable.
                    output.setExecutable(
                        target.startsWith("lib/") || file.mode and 0b001_001_001 != 0,
                        false,
                    )
                }
            }
        }
        if (wanted.isNotEmpty()) throw GradleException("${deb.name} 缺少 ${wanted.keys}")
    }

    private fun digest(file: File): String =
        MessageDigest.getInstance("SHA-256").digest(file.readBytes()).joinToString("") {
            "%02x".format(it)
        }
}
