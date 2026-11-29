package com.github.rosetta.gradle

import java.io.File
import java.security.MessageDigest
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Builds the xta64 loader with xta64-build and assembles it with the Box64 rc file, the license
 * and a SHA256SUMS manifest. The AArch64 glibc closure it loads comes from :runtime.
 */
abstract class Xta64Payload : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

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
        // 运行库提取归 :runtime，配置与许可证目录因此各自建立。
        box64.get().file("system/box64.box64rc").asFile.copyTo(
            File(payload, "etc/box64rc").apply { parentFile.mkdirs() },
        )
        box64.get().file("LICENSE").asFile.copyTo(
            File(payload, "licenses/box64").apply { parentFile.mkdirs() },
        )
        val manifest = payload.walkTopDown().filter { it.isFile }
            .map { it.relativeTo(payload).invariantSeparatorsPath }.sorted()
            .joinToString("") { "${digest(File(payload, it))}  $it\n" }
        File(payload, "SHA256SUMS").writeText(manifest)
    }

    private fun digest(file: File): String =
        MessageDigest.getInstance("SHA-256").digest(file.readBytes()).joinToString("") {
            "%02x".format(it)
        }
}
