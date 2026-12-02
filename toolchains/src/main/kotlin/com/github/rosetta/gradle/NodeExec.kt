package com.github.rosetta.gradle

import java.io.File

/** Runs Node.js with the toolchain's resolved executable and PATH. */
abstract class NodeExec : ToolExec() {
    override fun toolDirectories(toolchain: Toolchain): List<String> =
        listOf(File(toolchain.node).parent)

    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.node
    }
}
