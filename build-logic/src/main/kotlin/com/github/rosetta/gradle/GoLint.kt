package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Checks gofmt, then runs golangci-lint for android/arm64 (with and without the mobile assets
 * tag) and for the development host. golangci-lint keeps its own cache, so the task always runs.
 */
abstract class GoLint : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:InputFiles
    abstract val sources: ConfigurableFileCollection

    @get:InputFile
    abstract val golangci: RegularFileProperty

    @get:InputFile
    abstract val config: RegularFileProperty

    @get:Internal
    abstract val moduleDirectory: DirectoryProperty

    /** Directories searched before the toolchain PATH. */
    @get:Internal
    abstract val searchDirectories: ListProperty<String>

    /** Packages of the programs that run on the development host. */
    @get:Input
    abstract val hostPackages: ListProperty<String>

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun lint() {
        val tools = toolchain.get()
        val gofmt = File(tools.go).resolveSibling("gofmt").absolutePath
        val unformatted = ByteArrayOutputStream()
        execOperations.exec {
            commandLine(listOf(gofmt, "-l") + sources.files.map { it.absolutePath }.sorted())
            standardOutput = unformatted
        }
        if (unformatted.size() > 0) throw GradleException("gofmt 未格式化:\n$unformatted")
        val run = listOf(
            golangci.get().asFile.absolutePath,
            "run",
            "--config",
            config.get().asFile.absolutePath,
        )
        val android = mapOf(
            "GOOS" to "android",
            "GOARCH" to "arm64",
            "CGO_ENABLED" to "1",
            "CC" to tools.androidClang.absolutePath,
        )
        lint(tools, android, run + "./...")
        lint(tools, android, run + listOf("--build-tags", "rosetta_mobile_assets", "./..."))
        lint(tools, mapOf("CGO_ENABLED" to "0"), run + hostPackages.get())
    }

    private fun lint(tools: Toolchain, target: Map<String, String>, command: List<String>) {
        execOperations.exec {
            workingDir(moduleDirectory)
            environment(
                "PATH",
                (searchDirectories.get() + tools.searchPath).joinToString(File.pathSeparator),
            )
            environment("GOFLAGS", "-buildvcs=false")
            environment(target)
            commandLine(command)
        }
    }
}
