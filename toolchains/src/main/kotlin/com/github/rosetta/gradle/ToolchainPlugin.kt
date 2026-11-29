package com.github.rosetta.gradle

import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.api.provider.Provider
import org.gradle.api.reflect.TypeOf

/**
 * Gives a build script the shared [Toolchain] as `toolchain`. Task types in this package find
 * the service themselves; the extension is for scripts that pass a tool to a task they configure.
 */
class ToolchainPlugin : Plugin<Project> {
    override fun apply(project: Project) {
        project.extensions.add(
            object : TypeOf<Provider<Toolchain>>() {},
            "toolchain",
            Toolchain.register(project),
        )
    }
}
