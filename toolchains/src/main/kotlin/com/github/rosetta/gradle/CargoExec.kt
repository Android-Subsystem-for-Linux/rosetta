package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input

/** Runs `cargo`; shim's build script finds Go through `GO`. */
abstract class CargoExec : ToolExec() {
    /** Provides the NDK linker, C/C++ compiler and libclang for `--target aarch64-linux-android`. */
    @get:Input
    abstract val android: Property<Boolean>

    /** Provides the pinned Zig compiler, SDK CMake and NDK libclang for guest builds like xta64. */
    @get:Input
    abstract val zig: Property<Boolean>

    init {
        android.convention(false)
        zig.convention(false)
    }

    override fun toolDirectories(toolchain: Toolchain): List<String> = buildList {
        add(File(toolchain.cargo).parent)
        add(File(toolchain.go).parent)
        if (zig.get()) {
            add(File(toolchain.zig).parent)
            add(toolchain.cmake.parent)
            toolchain.ndkPythonBin?.let { add(it.absolutePath) }
        }
    }

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.cargo
        environment.remove("GOROOT")
        environment("GO", toolchain.go)
        if (android.get()) {
            environment(toolchain.androidCargoEnvironment)
            environment("LIBCLANG_PATH", toolchain.ndkLibClangDir.absolutePath)
        }
        if (zig.get()) {
            environment("XTA64_ZIG", toolchain.zig)
            environment("LIBCLANG_PATH", toolchain.ndkLibClangDir.absolutePath)
        }
    }
}
