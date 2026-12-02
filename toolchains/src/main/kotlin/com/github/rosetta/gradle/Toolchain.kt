package com.github.rosetta.gradle

import java.io.ByteArrayOutputStream
import java.io.File
import javax.inject.Inject
import org.gradle.api.GradleException
import org.gradle.api.Project
import org.gradle.api.Task
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.provider.Provider
import org.gradle.api.services.BuildService
import org.gradle.api.services.BuildServiceParameters
import org.gradle.process.ExecOperations

/**
 * The external tools of one build, each resolved on first use.
 *
 * A tool is taken from `local.properties` (`<name>.bin`, next to `sdk.dir`), then from the build
 * PATH, then from a login shell: an IDE started from Finder and its daemon inherit launchd's
 * minimal PATH and do not see Homebrew or rustup.
 */
abstract class Toolchain @Inject constructor(private val execOperations: ExecOperations) :
    BuildService<Toolchain.Parameters> {
    interface Parameters : BuildServiceParameters {
        /** The entries of the root `local.properties`. */
        val localProperties: MapProperty<String, String>
        val ambientPath: Property<String>
        val androidHome: Property<String>
        val ndkVersion: Property<String>
        val cmakeVersion: Property<String>
        val minSdk: Property<String>
        val gradleUserHome: Property<String>
        val vcpkgDownloads: Property<String>
        val vcpkgBinaryCache: Property<String>
        val rootDir: Property<String>
    }

    val go: String by lazy { resolve("go") }
    val cargo: String by lazy { resolve("cargo") }
    val node: String by lazy { resolve("node") }
    val npx: String by lazy { resolve("npx") }

    /** Like AGP: `sdk.dir` from `local.properties`, then `ANDROID_HOME`. */
    val sdk: File by lazy {
        val path = parameters.localProperties.get()["sdk.dir"] ?: parameters.androidHome.orNull
            ?: throw GradleException(
                "未找到 Android SDK：local.properties 的 sdk.dir 与 ANDROID_HOME 都未设置",
            )
        File(path)
    }

    /** The SDK CMake, which ships the Ninja every CMake build here uses. */
    val cmake: File by lazy {
        val bin = sdk.resolve("cmake/${parameters.cmakeVersion.get()}/bin")
        if (!bin.resolve("ninja").canExecute()) throw GradleException("缺少 SDK CMake：$bin")
        bin.resolve("cmake")
    }
    val ninja: File get() = cmake.resolveSibling("ninja")

    val ndk: File by lazy { sdk.resolve("ndk/${parameters.ndkVersion.get()}") }

    val ndkBin: File by lazy {
        ndk.resolve("toolchains/llvm/prebuilt").listFiles()?.singleOrNull { it.isDirectory }
            ?.resolve("bin") ?: throw GradleException("缺少 Android NDK：$ndk")
    }

    val minSdk: String get() = parameters.minSdk.get()

    val rootDir: File get() = File(parameters.rootDir.get())

    /** Shared vcpkg downloads cache outside any Gradle task output directory. */
    val vcpkgDownloads: File
        get() = parameters.vcpkgDownloads.orNull?.takeIf { it.isNotBlank() }?.let(::File)
            ?: File(parameters.gradleUserHome.get(), "caches/rosetta-vcpkg/downloads")

    /** Shared vcpkg binary cache persisted across clean builds under Gradle user home. */
    val vcpkgBinaryCache: File
        get() = parameters.vcpkgBinaryCache.orNull?.takeIf { it.isNotBlank() }?.let(::File)
            ?: File(parameters.gradleUserHome.get(), "caches/rosetta-vcpkg/archives")

    /** The NDK clang for arm64 at the application's minimum API. */
    val androidClang: File get() = ndkBin.resolve("aarch64-linux-android$minSdk-clang")

    /** The pinned clang-format shipped inside the Android NDK LLVM toolchain. */
    val clangFormat: File by lazy {
        val name = if (File.separatorChar == '\\') "clang-format.exe" else "clang-format"
        ndkBin.resolve(name).also {
            if (!it.canExecute()) throw GradleException("Android NDK 缺少 clang-format：$it")
        }
    }

    /** Optional local cosmocc directory override (`cosmocc.dir` in `local.properties`). */
    val cosmoccDir: File? by lazy {
        parameters.localProperties.get()["cosmocc.dir"]?.takeIf { it.isNotBlank() }?.let { path ->
            val directory = File(path)
            if (!directory.resolve("bin/apelink").canExecute()) {
                throw GradleException("cosmocc.dir 缺少可执行 bin/apelink：$path")
            }
            directory.absoluteFile
        }
    }

    /** Optional local vcpkg root override (`vcpkg.root` in `local.properties`). */
    val vcpkgRoot: File? by lazy {
        parameters.localProperties.get()["vcpkg.root"]?.takeIf { it.isNotBlank() }?.let { path ->
            val directory = File(path)
            val executable = if (File.separatorChar == '\\') "vcpkg.exe" else "vcpkg"
            if (!directory.resolve(executable).canExecute()) {
                throw GradleException("vcpkg.root 缺少可执行 $executable：$path")
            }
            directory.absoluteFile
        }
    }

    /** What Cargo and the cc crate need to build for aarch64-linux-android. */
    val androidCargoEnvironment: Map<String, String> get() = mapOf(
        "CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER" to androidClang.absolutePath,
        "CC_aarch64_linux_android" to androidClang.absolutePath,
        "CXX_aarch64_linux_android" to
            ndkBin.resolve("aarch64-linux-android$minSdk-clang++").absolutePath,
        "AR_aarch64_linux_android" to ndkBin.resolve("llvm-ar").absolutePath,
    )

    /** The directories of go, cargo, node/npx (when present) and CMake ahead of the build PATH. */
    val searchPath: String by lazy {
        val tools = listOf(go, cargo) + listOfNotNull(find("node"), find("npx")) + cmake.path
        val ambient = parameters.ambientPath.get()
        (tools.map { File(it).parent } + listOf(ambient).filter { it.isNotEmpty() })
            .distinct().joinToString(File.pathSeparator)
    }

    private fun resolve(name: String): String = find(name) ?: throw GradleException(
        "未找到 $name：local.properties 的 $name.bin、构建 PATH 与登录 shell 都没有可执行文件。" +
            "从 Finder 启动的 IDE 看不到 Homebrew/rustup 的目录，可在 local.properties 写 " +
            "$name.bin=/绝对路径。",
    )

    private fun find(name: String): String? {
        parameters.localProperties.get()["$name.bin"]?.takeIf { it.isNotBlank() }?.let { declared ->
            val binary = File(declared)
            if (!binary.canExecute()) throw GradleException("$name.bin 不是可执行的 $name：$declared")
            return binary.absolutePath
        }
        val names = if (File.separatorChar ==
            '\\'
        ) {
            listOf("$name.exe", "$name.bat")
        } else {
            listOf(name)
        }
        for (directory in parameters.ambientPath.get().split(File.pathSeparator)) {
            if (directory.isEmpty()) continue
            for (candidate in names) {
                val binary = File(directory, candidate)
                if (binary.canExecute()) return binary.absolutePath
            }
        }
        val shell =
            listOf("/bin/zsh", "/bin/sh").firstOrNull { File(it).canExecute() } ?: return null
        val output = ByteArrayOutputStream()
        execOperations.exec {
            commandLine(shell, "-lc", "command -v $name")
            standardOutput = output
            isIgnoreExitValue = true
        }
        return output.toString().lineSequence().map { it.trim() }
            .lastOrNull { it.startsWith("/") && File(it).canExecute() }
    }

    companion object {
        /** Points a task's toolchain property at the shared service and declares the use. */
        fun attach(task: Task, property: Property<Toolchain>) {
            val service = register(task.project)
            property.set(service)
            task.usesService(service)
        }

        /** The build's single instance; every project and task type obtains it here. */
        fun register(project: Project): Provider<Toolchain> =
            project.gradle.sharedServices.registerIfAbsent(
                "rosettaToolchain",
                Toolchain::class.java,
            ) {
                val root = project.rootDir
                val properties = java.util.Properties()
                root.resolve("local.properties").takeIf { it.isFile }
                    ?.reader()?.use { properties.load(it) }
                val providers = project.providers
                parameters.localProperties.set(
                    properties.stringPropertyNames().associateWith(properties::getProperty),
                )
                parameters.ambientPath.set(providers.environmentVariable("PATH").orElse(""))
                parameters.androidHome.set(providers.environmentVariable("ANDROID_HOME"))
                parameters.ndkVersion.set(providers.gradleProperty("ndkVersion"))
                parameters.cmakeVersion.set(providers.gradleProperty("cmakeVersion"))
                parameters.minSdk.set(providers.gradleProperty("androidMinSdk"))
                parameters.gradleUserHome.set(project.gradle.gradleUserHomeDir.absolutePath)
                parameters.vcpkgDownloads.set(providers.environmentVariable("VCPKG_DOWNLOADS"))
                parameters.vcpkgBinaryCache.set(
                    providers.environmentVariable("VCPKG_DEFAULT_BINARY_CACHE"),
                )
                parameters.rootDir.set(root.absolutePath)
            }
    }
}
