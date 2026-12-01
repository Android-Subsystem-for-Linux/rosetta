package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputFile
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/** Writes the current commit and dirty marker into a file consumed by the bundler. */
abstract class GitRevision : DefaultTask() {
    @get:Internal
    abstract val gitDirectory: DirectoryProperty

    @get:OutputFile
    abstract val revisionFile: RegularFileProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        // 工作树内容不在输入里，每次都要真正执行 git，否则提交后版本号会停在旧值。
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun write() {
        val directory = gitDirectory.get().asFile
        val revision = capture(directory, "rev-parse", "HEAD").ifEmpty { "unknown" }
        val dirty = capture(directory, "status", "--porcelain").isNotEmpty()
        val text = if (revision != "unknown" && dirty) "$revision-dirty" else revision
        revisionFile.get().asFile.apply {
            parentFile.mkdirs()
            writeText(text)
        }
    }

    private fun capture(directory: File, vararg args: String): String {
        val stdout = ByteArrayOutputStream()
        execOperations.exec {
            workingDir = directory
            commandLine(listOf("git") + args)
            standardOutput = stdout
            isIgnoreExitValue = true
        }
        return stdout.toString().trim()
    }
}
