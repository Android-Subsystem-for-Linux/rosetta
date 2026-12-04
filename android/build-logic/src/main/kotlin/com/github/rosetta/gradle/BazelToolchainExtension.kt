package com.github.rosetta.gradle

import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property

/** Resolved Bazel executable, pinned version, and origin exposed by `rosetta.bazel.toolchain`. */
abstract class BazelToolchainExtension {
    abstract val version: Property<String>
    abstract val executable: RegularFileProperty
    abstract val source: Property<String>
}
