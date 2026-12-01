package com.github.rosetta.gradle

/** Runs Node.js with the toolchain's resolved executable and PATH. */
abstract class NodeExec : ToolExec() {
    override fun prepare(toolchain: Toolchain) {
        executable = toolchain.node
    }
}
