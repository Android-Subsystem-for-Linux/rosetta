package com.github.rosetta.gradle

import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input

/** Runs a pinned pnpm through npx, so the build needs only Node.js. */
abstract class PnpmExec : ToolExec() {
    /** The npm package spec of pnpm, such as `pnpm@12.22.0`. */
    @get:Input
    abstract val pnpm: Property<String>

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.npx
        setArgs(listOf("--yes", pnpm.get()) + args.orEmpty())
    }
}
