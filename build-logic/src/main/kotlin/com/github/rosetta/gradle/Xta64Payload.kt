package com.github.rosetta.gradle

import java.io.File
import java.security.MessageDigest
import javax.inject.Inject
import org.apache.commons.compress.archivers.ar.ArArchiveInputStream
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations
import org.tukaani.xz.XZInputStream

/**
 * Builds the xta64 loader with xta64-build and assembles it with the Debian arm64 glibc closure
 * it loads with, the Box64 rc file, the licenses and a SHA256SUMS manifest.
 */
abstract class Xta64Payload : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:InputFiles
    abstract val packages: ConfigurableFileCollection

    /** Package file name to its pinned SHA-256. */
    @get:Input
    abstract val sha256: MapProperty<String, String>

    /** `<package file>!<path in data.tar>` to the path under xta64/. */
    @get:Input
    abstract val members: MapProperty<String, String>

    @get:InputFiles
    abstract val loaderSources: ConfigurableFileCollection

    @get:Internal
    abstract val box64: DirectoryProperty

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
    }

    @TaskAction
    fun assemble() {
        val tools = toolchain.get()
        val root = outputDirectory.get().asFile
        root.deleteRecursively()
        val payload = File(root, "xta64")
        execOperations.exec {
            environment("PATH", tools.searchPath)
            commandLine(
                tools.cargo, "run", "--quiet", "--locked",
                "--manifest-path",
                workspace.get().file("xta64/tools/xta64-build/Cargo.toml").asFile,
                "--", "loader", payload, "--strip",
            )
        }
        for (deb in packages.files) extract(deb, payload)
        box64.get().file("system/box64.box64rc").asFile.copyTo(File(payload, "lib/box64rc"))
        box64.get().file("LICENSE").asFile.copyTo(File(payload, "licenses/box64"))
        val manifest = payload.walkTopDown().filter { it.isFile }
            .map { it.relativeTo(payload).invariantSeparatorsPath }.sorted()
            .joinToString("") { "${digest(File(payload, it))}  $it\n" }
        File(payload, "SHA256SUMS").writeText(manifest)
    }

    private fun extract(deb: File, payload: File) {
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
                    val output = File(payload, target).apply { parentFile.mkdirs() }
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
