package com.github.rosetta.gradle

import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Configures a CMake project with the SDK CMake and Ninja, then builds the given targets.
 * The build directory keeps its cache between runs unless [fresh] is set.
 */
abstract class CMakeBuild : DefaultTask() {
    @get:Internal
    abstract val toolchain: Property<Toolchain>

    @get:Internal
    abstract val sourceDirectory: DirectoryProperty

    @get:Internal
    abstract val buildDirectory: DirectoryProperty

    @get:InputFile
    @get:Optional
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val toolchainFile: RegularFileProperty

    /** Uses the NDK toolchain for arm64-v8a at the application's minimum API. */
    @get:Input
    abstract val android: Property<Boolean>

    @get:Input
    abstract val definitions: MapProperty<String, String>

    /** Other configure options, such as warning switches. */
    @get:Input
    abstract val configureArguments: ListProperty<String>

    @get:Input
    abstract val targets: ListProperty<String>

    /** Deletes the build directory first, for builds whose cache does not follow its inputs. */
    @get:Input
    abstract val fresh: Property<Boolean>

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
        android.convention(false)
        fresh.convention(false)
    }

    @TaskAction
    fun build() {
        val tools = toolchain.get()
        val build = buildDirectory.get().asFile
        if (fresh.get()) build.deleteRecursively()
        val configure = buildList {
            addAll(listOf("-S", sourceDirectory.get().asFile.path, "-B", build.path, "-G", "Ninja"))
            add("-DCMAKE_MAKE_PROGRAM=${tools.ninja}")
            toolchainFile.orNull?.let { add("-DCMAKE_TOOLCHAIN_FILE=${it.asFile.absolutePath}") }
            if (android.get()) {
                val ndkToolchain = tools.ndk.resolve("build/cmake/android.toolchain.cmake")
                add("-DCMAKE_TOOLCHAIN_FILE=$ndkToolchain")
                add("-DANDROID_ABI=arm64-v8a")
                add("-DANDROID_PLATFORM=android-${tools.minSdk}")
            }
            for ((name, value) in definitions.get()) add("-D$name=$value")
            addAll(configureArguments.get())
        }
        cmake(tools, configure)
        cmake(
            tools,
            listOf("--build", build.path) + targets.get().flatMap { listOf("--target", it) },
        )
    }

    private fun cmake(tools: Toolchain, arguments: List<String>) {
        execOperations.exec {
            environment("PATH", tools.searchPath)
            commandLine(listOf(tools.cmake.path) + arguments)
        }
    }
}
