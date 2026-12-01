package com.github.rosetta.gradle

import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

/**
 * Configures a CMake project with the SDK CMake and Ninja, then builds the given targets.
 * Supports optional Android NDK, vcpkg manifest mode, and cosmocc cross-compilation.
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

    /** Optional `prepareVcpkg` stamp file; enables vcpkg manifest mode when non-empty. */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val vcpkgStamp: ConfigurableFileCollection

    @get:Input
    @get:Optional
    abstract val vcpkgTriplet: Property<String>

    @get:InputDirectory
    @get:Optional
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val vcpkgOverlayTriplets: DirectoryProperty

    @get:InputDirectory
    @get:Optional
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val vcpkgOverlayPorts: DirectoryProperty

    /** Optional `prepareCosmocc` stamp file; exports COSMOCC_DIR and deterministic flags. */
    @get:InputFile
    @get:Optional
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val cosmoccStamp: RegularFileProperty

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

    /** Extra environment variables passed to CMake configure and build invocations. */
    @get:Input
    abstract val environmentVariables: MapProperty<String, String>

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

        val env = LinkedHashMap<String, String>()
        env.putAll(environmentVariables.get())

        cosmoccStamp.orNull?.asFile?.let { stamp ->
            env["COSMOCC_DIR"] = PrepareCosmocc.resolveRootFromStamp(stamp).absolutePath
            env["ROSETTA_REPO_ROOT"] = tools.rootDir.absolutePath
            env.putIfAbsent("SOURCE_DATE_EPOCH", "0")
        }

        val vcpkgRoot = vcpkgStamp.files.singleOrNull()?.let(PrepareVcpkg::resolveRootFromStamp)
        val ndkToolchain = tools.ndk.resolve("build/cmake/android.toolchain.cmake")

        val configure = buildList {
            addAll(listOf("-S", sourceDirectory.get().asFile.path, "-B", build.path, "-G", "Ninja"))
            add("-DCMAKE_MAKE_PROGRAM=${tools.ninja}")

            if (vcpkgRoot != null) {
                tools.vcpkgDownloads.mkdirs()
                tools.vcpkgBinaryCache.mkdirs()
                env["VCPKG_DISABLE_METRICS"] = "1"
                env["VCPKG_DOWNLOADS"] = tools.vcpkgDownloads.absolutePath
                env["VCPKG_DEFAULT_BINARY_CACHE"] = tools.vcpkgBinaryCache.absolutePath

                val vcpkgToolchain = vcpkgRoot.resolve("scripts/buildsystems/vcpkg.cmake")
                add("-DCMAKE_TOOLCHAIN_FILE=${vcpkgToolchain.absolutePath}")

                if (android.get()) {
                    env["ANDROID_NDK_HOME"] = tools.ndk.absolutePath
                    add("-DVCPKG_CHAINLOAD_TOOLCHAIN_FILE=${ndkToolchain.absolutePath}")
                    add("-DVCPKG_TARGET_TRIPLET=${vcpkgTriplet.orNull ?: "arm64-android"}")
                    add("-DANDROID_ABI=arm64-v8a")
                    add("-DANDROID_PLATFORM=android-${tools.minSdk}")
                } else {
                    vcpkgTriplet.orNull?.let { add("-DVCPKG_TARGET_TRIPLET=$it") }
                    toolchainFile.orNull?.let {
                        add("-DVCPKG_CHAINLOAD_TOOLCHAIN_FILE=${it.asFile.absolutePath}")
                    }
                }
                vcpkgOverlayTriplets.orNull?.let {
                    add("-DVCPKG_OVERLAY_TRIPLETS=${it.asFile.absolutePath}")
                }
                vcpkgOverlayPorts.orNull?.let {
                    add("-DVCPKG_OVERLAY_PORTS=${it.asFile.absolutePath}")
                }
                val buildtrees = build.resolve("vcpkg-buildtrees").absolutePath
                val packages = build.resolve("vcpkg-packages").absolutePath
                val options = listOf(
                    "--x-buildtrees-root=$buildtrees",
                    "--x-packages-root=$packages",
                    "--no-print-usage",
                ).joinToString(";")
                add("-DVCPKG_INSTALL_OPTIONS=$options")
            } else {
                toolchainFile.orNull?.let {
                    add("-DCMAKE_TOOLCHAIN_FILE=${it.asFile.absolutePath}")
                }
                if (android.get()) {
                    add("-DCMAKE_TOOLCHAIN_FILE=${ndkToolchain.absolutePath}")
                    add("-DANDROID_ABI=arm64-v8a")
                    add("-DANDROID_PLATFORM=android-${tools.minSdk}")
                }
            }

            for ((name, value) in definitions.get()) add("-D$name=$value")
            addAll(configureArguments.get())
        }

        cmake(tools, env, configure)
        cmake(
            tools,
            env,
            listOf("--build", build.path) + targets.get().flatMap { listOf("--target", it) },
        )
    }

    private fun cmake(tools: Toolchain, env: Map<String, String>, arguments: List<String>) {
        execOperations.exec {
            environment("PATH", tools.searchPath)
            environment(env)
            commandLine(listOf(tools.cmake.path) + arguments)
        }
    }
}
