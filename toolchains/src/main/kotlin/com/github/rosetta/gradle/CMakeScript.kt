package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity

/**
 * Runs a standalone `cmake -P` script with toolchain-managed CMake and optional Bazel on PATH.
 */
abstract class CMakeScript : ToolExec() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val script: RegularFileProperty

    @get:Input
    abstract val definitions: MapProperty<String, String>

    /** Adds the toolchain's pinned Bazel binary to PATH and passes `-DBAZEL=...`. */
    @get:Input
    abstract val bazel: Property<Boolean>

    /** Passes `-DNDK_LLVM_ROOT=...` pointing to the pinned Android NDK's LLVM prebuilt root. */
    @get:Input
    abstract val ndkLlvm: Property<Boolean>

    /** Adds Cargo/rustc to PATH and passes `-DRUSTC=...`. */
    @get:Input
    abstract val rust: Property<Boolean>

    init {
        bazel.convention(false)
        ndkLlvm.convention(false)
        rust.convention(false)
    }

    override fun toolDirectories(toolchain: Toolchain): List<String> = buildList {
        add(toolchain.cmake.parent)
        if (bazel.get()) add(File(toolchain.bazel).parent)
        if (rust.get()) add(File(toolchain.cargo).parent)
    }

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.cmake.path
        val args = buildList {
            if (bazel.get() && !definitions.get().containsKey("BAZEL")) {
                add("-DBAZEL=${toolchain.bazel}")
            }
            if (ndkLlvm.get() && !definitions.get().containsKey("NDK_LLVM_ROOT")) {
                add("-DNDK_LLVM_ROOT=${toolchain.ndkBin.parentFile.absolutePath}")
            }
            if (rust.get() && !definitions.get().containsKey("RUSTC")) {
                val rustcName = if (File.separatorChar == '\\') "rustc.exe" else "rustc"
                add("-DRUSTC=${File(toolchain.cargo).resolveSibling(rustcName).absolutePath}")
            }
            for ((name, value) in definitions.get()) add("-D$name=$value")
            add("-P")
            add(script.get().asFile.absolutePath)
        }
        setArgs(args)
    }
}
