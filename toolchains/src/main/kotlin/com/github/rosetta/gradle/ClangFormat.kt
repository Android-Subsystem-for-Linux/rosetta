package com.github.rosetta.gradle

import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Checks or formats C/C++ sources using the pinned clang-format from the Android NDK.
 */
abstract class ClangFormat : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val styleFile: RegularFileProperty

    /** When true, checks formatting with `--dry-run --Werror`; when false, formats in place. */
    @get:Input
    abstract val checkOnly: Property<Boolean>

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
        checkOnly.convention(true)
    }

    @TaskAction
    fun run() {
        val files = sources.files.map { it.absolutePath }.sorted()
        if (files.isEmpty()) return
        val binary = toolchain.get().clangFormat.absolutePath
        val mode = if (checkOnly.get()) listOf("--dry-run", "--Werror") else listOf("-i")
        val styleArg = "--style=file:${styleFile.get().asFile.absolutePath}"
        execOperations.exec {
            commandLine(listOf(binary, styleArg) + mode + files)
        }
    }
}
