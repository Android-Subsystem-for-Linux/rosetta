package com.github.rosetta.gradle

import groovy.json.JsonOutput
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.DuplicatesStrategy
import org.gradle.api.file.FileSystemOperations
import org.gradle.api.file.FileTree
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

/**
 * Stages the runtime assets: the source assets plus the generated payloads under
 * `uncompressed/`, with `uncompressed.exec.json` listing the files that keep the execute bit.
 */
abstract class RuntimeAssets : DefaultTask() {
    @get:Internal
    abstract val sourceAssets: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    val sourceFiles: FileTree get() = sourceAssets.asFileTree

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val generated: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:Inject
    abstract val fileOperations: FileSystemOperations

    // Gradle's file-content snapshots do not include changes to the execute bit.
    @get:Input
    val executableFiles: List<String>
        get() = (listOf(sourceAssets.dir("uncompressed").get().asFile) + generated.files)
            .flatMap { root ->
                root.walkTopDown().filter { it.isFile && it.canExecute() }
                    .map { it.relativeTo(root).invariantSeparatorsPath }.toList()
            }.sorted()

    @TaskAction
    fun stage() {
        val output = outputDirectory.get().asFile
        fileOperations.sync {
            from(sourceAssets)
            for (dir in generated.files) {
                from(dir) { into("uncompressed") }
            }
            into(output)
            duplicatesStrategy = DuplicatesStrategy.FAIL
        }
        output.resolve("uncompressed.exec.json").writeText(JsonOutput.toJson(executableFiles))
    }
}
