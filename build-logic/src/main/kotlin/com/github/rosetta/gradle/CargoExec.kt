package com.github.rosetta.gradle

import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input

/** Runs `cargo`; shim's build script finds Go through `GO`. */
abstract class CargoExec : ToolExec() {
    /** Provides the NDK linker and C compiler for `--target aarch64-linux-android`. */
    @get:Input
    abstract val android: Property<Boolean>

    init {
        android.convention(false)
    }

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.cargo
        environment("GO", toolchain.go)
        if (android.get()) environment(toolchain.androidCargoEnvironment)
    }
}
