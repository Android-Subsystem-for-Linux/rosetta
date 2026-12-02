package com.github.rosetta.gradle

import java.io.File
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

/**
 * Verifies a single pinned prebuilt binary by SHA-256 and stages it as an executable file
 * at [targetPath] inside [outputDirectory].
 */
abstract class VerifiedBinary : PayloadTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NAME_ONLY)
    abstract val binary: ConfigurableFileCollection

    @get:Input
    abstract val sha256: Property<String>

    @get:Input
    abstract val targetPath: Property<String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @TaskAction
    fun stage() {
        val source = binary.singleFile
        val expected = sha256.get()
        val actual = digest(source)
        if (actual != expected) {
            throw GradleException("${source.name} 的 SHA-256 为 $actual，期望 $expected")
        }
        val output = outputDirectory.get().asFile
        output.deleteRecursively()
        val target = File(output, targetPath.get()).apply { parentFile.mkdirs() }
        source.copyTo(target, overwrite = true)
        target.setExecutable(true, false)
    }
}
