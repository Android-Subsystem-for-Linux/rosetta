package com.github.rosetta.gradle

import groovy.json.JsonOutput
import java.io.File
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.DuplicatesStrategy
import org.gradle.api.file.FileSystemOperations
import org.gradle.api.file.FileTree
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

/**
 * Stages an optional module's guest resources under `mnt/files/` together with an optional
 * prebuilt payload directory, and writes its execute-bit manifest under `mnt/manifests/<name>.json`.
 */
abstract class ModuleRuntimeAssets : DefaultTask() {
    @get:Internal
    abstract val sourceAssets: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    val sourceFiles: FileTree get() = sourceAssets.asFileTree

    @get:Optional
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val bundleDirectory: DirectoryProperty

    /** Target path beneath `mnt/files/` where [bundleDirectory] is placed, e.g. `graphics`. */
    @get:Input
    abstract val bundleSubdir: Property<String>

    /** Manifest filename stem under `mnt/manifests/<manifestName>.json`. */
    @get:Input
    abstract val manifestName: Property<String>

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @get:Inject
    abstract val fileOperations: FileSystemOperations

    // Gradle's file-content snapshots do not include changes to the execute bit.
    @get:Input
    val executableFiles: List<String>
        get() {
            val fromSource = collectExecutables(sourceAssets.dir("mnt/files").get().asFile, "")
            val bundle = bundleDirectory.orNull?.asFile
            val fromBundle = if (bundle != null && bundle.isDirectory) {
                collectExecutables(bundle, bundleSubdir.get().trim('/'))
            } else {
                emptyList()
            }
            return (fromSource + fromBundle).distinct().sorted()
        }

    @TaskAction
    fun stage() {
        val output = outputDirectory.get().asFile
        val bundle = bundleDirectory.orNull?.asFile
        val subdir = bundleSubdir.get().trim('/')
        fileOperations.sync {
            from(sourceAssets)
            if (bundle != null && bundle.isDirectory) {
                from(bundle) { into("mnt/files/$subdir") }
            }
            into(output)
            duplicatesStrategy = DuplicatesStrategy.FAIL
        }
        val manifest = output.resolve("mnt/manifests/${manifestName.get()}.json")
        manifest.parentFile.mkdirs()
        manifest.writeText(
            JsonOutput.prettyPrint(JsonOutput.toJson(executableTree(executableFiles))) + "\n",
        )
    }

    private fun collectExecutables(root: File, prefix: String): List<String> {
        if (!root.isDirectory) return emptyList()
        return root.walkTopDown().filter { it.isFile && isExecutableResource(it, root) }
            .map { file ->
                val rel = file.relativeTo(root).invariantSeparatorsPath
                if (prefix.isEmpty()) rel else "$prefix/$rel"
            }.toList()
    }

    private fun isExecutableResource(file: File, root: File): Boolean {
        if (file.canExecute()) return true
        val rel = file.relativeTo(root).invariantSeparatorsPath
        return rel.contains(".so") && (rel.startsWith("lib/") || rel.contains("/lib/"))
    }

    private fun executableTree(names: List<String>): Map<String, Any> =
        names.groupBy { it.substringBefore('/') }.toSortedMap().mapValues { (name, entries) ->
            val children = entries.map { it.substringAfter('/') }
            if (entries.first() == name) true else executableTree(children)
        }
}
