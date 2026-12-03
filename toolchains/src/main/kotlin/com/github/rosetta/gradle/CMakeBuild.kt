package com.github.rosetta.gradle

import java.io.File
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
 * Supports optional Android NDK, vcpkg manifest mode (with overlay triplets/ports), cosmocc,
 * Zig cross-compilation, and Corrosion/Rust builds.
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

    /** Adds the toolchain's pinned Zig compiler to PATH (for musl/glibc guest builds). */
    @get:Input
    abstract val zig: Property<Boolean>

    /** Adds Cargo/rustc and NDK libclang (for Corrosion-based CMake projects). */
    @get:Input
    abstract val rust: Property<Boolean>

    /** Adds the toolchain's pinned Bazel binary to PATH and passes `-DBAZEL=...`. */
    @get:Input
    abstract val bazel: Property<Boolean>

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

    @get:Inject
    abstract val execOperations: ExecOperations

    init {
        Toolchain.attach(this, toolchain)
        android.convention(false)
        zig.convention(false)
        rust.convention(false)
        bazel.convention(false)
        fresh.convention(false)
    }

    @TaskAction
    fun build() {
        val tools = toolchain.get()
        val build = buildDirectory.get().asFile
        if (fresh.get()) build.deleteRecursively()

        val env = LinkedHashMap<String, String>()
        val extraDirs = mutableListOf(tools.cmake.parent)

        if (zig.get()) extraDirs += File(tools.zig).parent
        if (rust.get()) {
            extraDirs += File(tools.cargo).parent
            env["LIBCLANG_PATH"] = tools.ndkLibClangDir.absolutePath
        }
        val bazelBinary = if (bazel.get()) File(tools.bazel) else null
        if (bazelBinary != null) {
            extraDirs += bazelBinary.parent
        }

        cosmoccStamp.orNull?.asFile?.let { stamp ->
            env["COSMOCC_DIR"] = PrepareCosmocc.resolveRootFromStamp(stamp).absolutePath
            env["ROSETTA_REPO_ROOT"] = tools.rootDir.absolutePath
            env.putIfAbsent("SOURCE_DATE_EPOCH", "0")
        }

        val vcpkgRoot = vcpkgStamp.files.singleOrNull()?.let(PrepareVcpkg::resolveRootFromStamp)
        if (vcpkgRoot != null && File.separatorChar != '\\') {
            // On Unix hosts (notably macOS whose /usr/bin/python3 is 3.9), put NDK's bundled
            // Python 3.11+ ahead of PATH so vcpkg-tool-meson needs no host Python install.
            tools.ndkPythonBin?.let { extraDirs.add(0, it.absolutePath) }
        }
        val configure = buildConfigureArgs(tools, build, vcpkgRoot, bazelBinary, env)
        val path = tools.pathWith(extraDirs)
        cmake(tools, path, env, configure)
        cmake(
            tools,
            path,
            env,
            listOf("--build", build.path) + targets.get().flatMap { listOf("--target", it) },
        )
    }

    private fun buildConfigureArgs(
        tools: Toolchain,
        build: File,
        vcpkgRoot: File?,
        bazelBinary: File?,
        env: MutableMap<String, String>,
    ): List<String> = buildList {
        val ndkToolchain = tools.ndk.resolve("build/cmake/android.toolchain.cmake")
        addAll(listOf("-S", sourceDirectory.get().asFile.path, "-B", build.path, "-G", "Ninja"))
        add("-DCMAKE_MAKE_PROGRAM=${tools.ninja}")
        if (bazelBinary != null && !definitions.get().containsKey("BAZEL")) {
            add("-DBAZEL=${bazelBinary.absolutePath}")
        }

        if (vcpkgRoot != null) {
            tools.vcpkgDownloads.mkdirs()
            tools.vcpkgBinaryCache.mkdirs()
            env["VCPKG_DISABLE_METRICS"] = "1"
            env["VCPKG_DOWNLOADS"] = tools.vcpkgDownloads.absolutePath
            env["VCPKG_DEFAULT_BINARY_CACHE"] = tools.vcpkgBinaryCache.absolutePath

            val vcpkgToolchain = vcpkgRoot.resolve("scripts/buildsystems/vcpkg.cmake")
            add("-DCMAKE_TOOLCHAIN_FILE=${vcpkgToolchain.absolutePath}")
            add("-DVCPKG_HOST_TRIPLET=${ToolArchive.vcpkgHostTriplet()}")

            if (android.get()) {
                env["ANDROID_NDK_HOME"] = tools.ndk.absolutePath
                add("-DVCPKG_CHAINLOAD_TOOLCHAIN_FILE=${ndkToolchain.absolutePath}")
                add("-DVCPKG_TARGET_TRIPLET=${vcpkgTriplet.orNull ?: "arm64-android"}")
                add("-DANDROID_ABI=arm64-v8a")
                add("-DANDROID_PLATFORM=android-${tools.minSdk}")
            } else {
                vcpkgTriplet.orNull?.let { add("-DVCPKG_TARGET_TRIPLET=$it") }
                toolchainFile.orNull?.let {
                    val path = it.asFile.absolutePath
                    env["ROSETTA_VCPKG_CHAINLOAD_TOOLCHAIN"] = path
                    add("-DVCPKG_CHAINLOAD_TOOLCHAIN_FILE=$path")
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

    private fun cmake(
        tools: Toolchain,
        path: String,
        env: Map<String, String>,
        arguments: List<String>,
    ) {
        execOperations.exec {
            environment("PATH", path)
            environment(env)
            commandLine(listOf(tools.cmake.path) + arguments)
        }
    }
}
