package com.github.rosetta.gradle

import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Exec
import org.gradle.api.tasks.Internal

/**
 * Runs an external tool with a toolchain-managed PATH. Subclasses pick the executable, tool
 * directories and environment when the task runs, so configuring a build resolves no tool.
 */
abstract class ToolExec : Exec() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    /** Directories searched before the toolchain PATH, such as the built Go tools. */
    @get:Internal
    abstract val searchDirectories: ListProperty<String>

    init {
        Toolchain.attach(this, toolchain)
    }

    protected open fun toolDirectories(toolchain: Toolchain): List<String> = emptyList()

    protected open fun prepare(toolchain: Toolchain) {}

    override fun exec() {
        val tools = toolchain.get()
        prepare(tools)
        environment(
            "PATH",
            tools.pathWith(searchDirectories.get() + toolDirectories(tools)),
        )
        super.exec()
    }
}
