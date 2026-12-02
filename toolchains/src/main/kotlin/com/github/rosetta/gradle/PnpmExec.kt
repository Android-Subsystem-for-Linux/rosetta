package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input

/** Runs a pinned pnpm through npx, using the toolchain's resolved Node.js (>= 26). */
abstract class PnpmExec : ToolExec() {
    /** The npm package spec of pnpm, such as `pnpm@12.22.0`. */
    @get:Input
    abstract val pnpm: Property<String>

    override fun toolDirectories(toolchain: Toolchain): List<String> =
        listOf(File(toolchain.node).parent)

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.npx
        setArgs(listOf("--yes", pnpm.get()) + args.orEmpty())
    }
}
