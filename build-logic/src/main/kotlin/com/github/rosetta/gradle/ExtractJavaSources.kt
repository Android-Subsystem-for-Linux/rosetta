package com.github.rosetta.gradle

import java.util.zip.ZipFile
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction

/** Extracts the `.java` files of a sources jar, such as the one gomobile writes. */
abstract class ExtractJavaSources : DefaultTask() {
    @get:InputFile
    abstract val sourcesJar: RegularFileProperty

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @TaskAction
    fun extract() {
        val root = outputDirectory.get().asFile
        root.deleteRecursively()
        ZipFile(sourcesJar.get().asFile).use { archive ->
            for (item in archive.entries()) {
                if (item.isDirectory || !item.name.endsWith(".java")) continue
                val output = root.resolve(item.name)
                output.parentFile.mkdirs()
                archive.getInputStream(item).use { input ->
                    output.outputStream().use { input.copyTo(it) }
                }
            }
        }
    }
}
