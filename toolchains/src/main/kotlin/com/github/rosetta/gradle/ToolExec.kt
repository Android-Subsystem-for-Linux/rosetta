package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Exec
import org.gradle.api.tasks.Internal

/**
 * Runs an external tool with the toolchain's PATH. Subclasses pick the executable and its
 * environment from the toolchain when the task runs, so configuring a build resolves no tool.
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

    protected open fun prepare(toolchain: Toolchain) {}

    override fun exec() {
        val tools = toolchain.get()
        environment(
            "PATH",
            (searchDirectories.get() + tools.searchPath).joinToString(File.pathSeparator),
        )
        prepare(tools)
        super.exec()
    }
}
