package com.github.rosetta.gradle

import java.io.File
import javax.inject.Inject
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
 * and a SHA256SUMS manifest. The AArch64 glibc closure it loads comes from :sysroot.
 */
abstract class Xta64Payload : PayloadTask() {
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
        val path = tools.pathWith(
            buildList {
                add(File(tools.cargo).parent)
                add(File(tools.zig).parent)
                add(tools.cmake.parent)
                tools.ndkPythonBin?.let { add(it.absolutePath) }
            },
        )
        execOperations.exec {
            environment("PATH", path)
            environment("XTA64_ZIG", tools.zig)
            environment("LIBCLANG_PATH", tools.ndkLibClangDir.absolutePath)
            commandLine(
                tools.cargo, "run", "--quiet", "--locked",
                "--manifest-path",
                workspace.get().file("xta64/tools/xta64-build/Cargo.toml").asFile,
                "--", "loader", payload, "--strip",
            )
        }
        // 运行库提取归 :sysroot，配置与许可证目录因此各自建立。
        box64.get().file("system/box64.box64rc").asFile.copyTo(
            File(payload, "etc/box64rc").apply { parentFile.mkdirs() },
        )
        box64.get().file("LICENSE").asFile.copyTo(
            File(payload, "licenses/box64").apply { parentFile.mkdirs() },
        )
        writeManifest(payload)
    }
}
