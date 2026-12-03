package com.github.rosetta.gradle

import org.gradle.api.Project
import org.gradle.api.provider.Provider
import org.gradle.api.services.BuildService
import org.gradle.api.services.BuildServiceParameters

/**
 * Serializes Gradle invocations of the root Bazel server so parallel variants (e.g.
 * `assembleDebug assembleRelease`) do not contend on Bazel's workspace lock.
 */
abstract class BazelBuildLock : BuildService<BuildServiceParameters.None> {
    companion object {
        fun register(project: Project): Provider<BazelBuildLock> =
            project.gradle.sharedServices.registerIfAbsent(
                "rosettaBazelBuildLock",
                BazelBuildLock::class.java,
            ) {
                maxParallelUsages.set(1)
            }
    }
}
