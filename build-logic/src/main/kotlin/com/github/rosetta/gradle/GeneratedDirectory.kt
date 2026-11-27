package com.github.rosetta.gradle

import org.gradle.api.file.DirectoryProperty
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.Sync

/**
 * Syncs files into a directory that an Android variant registers as generated sources, which
 * requires the task to expose its output as a [DirectoryProperty].
 */
abstract class GeneratedDirectory : Sync() {
    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    init {
        into(outputDirectory)
    }
}
