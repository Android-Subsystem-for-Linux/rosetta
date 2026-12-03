package com.github.rosetta.gradle

import java.io.File
import javax.inject.Inject
import org.gradle.api.GradleException
import org.gradle.api.Project
import org.gradle.api.Task
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.provider.Provider
import org.gradle.api.provider.ProviderFactory
import org.gradle.api.services.BuildService
import org.gradle.api.services.BuildServiceParameters

/**
 * The external tools of one build, each resolved lazily on first use.
 *
 * Resolution order for self-contained tools (`go`, `node`/`npx`, `zig`, `bazel`):
 * 1. Explicit override in `local.properties` (`<name>.bin`, next to `sdk.dir`).
 * 2. Local binary found in the build PATH or a login shell when its version meets the requirement.
 * 3. Pinned official archive downloaded, SHA-256 verified and cached under
 *    `${GRADLE_USER_HOME}/caches/rosetta-toolchains/`.
 */
abstract class Toolchain @Inject constructor(private val providers: ProviderFactory) :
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

    private val isWindows: Boolean get() = File.separatorChar == '\\'

    private val toolchainCacheDir: File
        get() = File(parameters.gradleUserHome.get(), "caches/rosetta-toolchains")

    val go: String by lazy {
        resolveManaged(
            name = "go",
            versionArgs = listOf("version"),
            satisfies = ::goVersionSatisfies,
            spec = ToolArchive::go,
        )
    }

    val cargo: String by lazy { resolveHostOnly("cargo") }

    val node: String by lazy {
        resolveManaged(
            name = "node",
            versionArgs = listOf("-v"),
            satisfies = ::nodeVersionSatisfies,
            spec = ToolArchive::node,
        )
    }

    val npx: String by lazy {
        declaredOverride("npx")?.let { return@lazy it }
        val siblingName = if (isWindows) "npx.cmd" else "npx"
        val sibling = File(node).resolveSibling(siblingName)
        if (sibling.canExecute()) return@lazy sibling.absolutePath
        findOnHost("npx") ?: throw GradleException("未找到与 $node 配套的 $siblingName")
    }

    val zig: String by lazy {
        resolveManaged(
            name = "zig",
            versionArgs = listOf("version"),
            satisfies = { it.trim() == ToolArchive.ZIG_VERSION },
            spec = ToolArchive::zig,
        )
    }

    val bazel: String by lazy {
        resolveManaged(
            name = "bazel",
            versionArgs = listOf("--version"),
            satisfies = {
                Regex("""\bbazel\s+${Regex.escape(ToolArchive.BAZEL_VERSION)}\b""")
                    .containsMatchIn(it)
            },
            spec = ToolArchive::bazel,
        )
    }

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
        val ninjaName = if (isWindows) "ninja.exe" else "ninja"
        val cmakeName = if (isWindows) "cmake.exe" else "cmake"
        if (!bin.resolve(ninjaName).canExecute()) throw GradleException("缺少 SDK CMake：$bin")
        bin.resolve(cmakeName)
    }
    val ninja: File get() = cmake.resolveSibling(if (isWindows) "ninja.exe" else "ninja")

    val ndk: File by lazy { sdk.resolve("ndk/${parameters.ndkVersion.get()}") }

    val ndkBin: File by lazy {
        ndk.resolve("toolchains/llvm/prebuilt").listFiles()?.singleOrNull { it.isDirectory }
            ?.resolve("bin") ?: throw GradleException("缺少 Android NDK：$ndk")
    }

    /** Directory holding Android NDK's bundled `libclang` for `bindgen` (`LIBCLANG_PATH`). */
    val ndkLibClangDir: File by lazy {
        val prebuilt = ndkBin.parentFile
        val candidates = if (isWindows) {
            listOf(ndkBin)
        } else {
            listOf(prebuilt.resolve("lib"), prebuilt.resolve("lib64"))
        }
        val os = System.getProperty("os.name").lowercase()
        val linuxLibClang = Regex("""^libclang(?:-\d[\d.]*)?\.so(?:\.\d[\d.]*)?$""")
        val matches: (String) -> Boolean = when {
            isWindows -> { name -> name.equals("libclang.dll", ignoreCase = true) }
            os.contains("mac") -> { name -> name == "libclang.dylib" }
            else -> { name -> linuxLibClang.matches(name) }
        }
        candidates.firstOrNull { dir ->
            dir.listFiles()?.any { it.isFile && matches(it.name) } == true
        } ?: throw GradleException("Android NDK 缺少 libclang：$prebuilt")
    }

    /** Directory holding Android NDK's bundled Python 3.11+ (used by vcpkg-tool-meson on Unix). */
    val ndkPythonBin: File? by lazy {
        val root = ndkBin.parentFile.resolve("python3")
        if (isWindows) {
            root.takeIf { it.resolve("python.exe").isFile }
        } else {
            root.resolve("bin").takeIf { it.resolve("python3").canExecute() }
        }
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
    val androidClang: File
        get() {
            val suffix = if (isWindows) ".cmd" else ""
            return ndkBin.resolve("aarch64-linux-android$minSdk-clang$suffix")
        }

    private val androidClangxx: File
        get() {
            val suffix = if (isWindows) ".cmd" else ""
            return ndkBin.resolve("aarch64-linux-android$minSdk-clang++$suffix")
        }

    private val llvmAr: File
        get() = ndkBin.resolve(if (isWindows) "llvm-ar.exe" else "llvm-ar")

    /** The pinned clang-format shipped inside the Android NDK LLVM toolchain. */
    val clangFormat: File by lazy {
        val name = if (isWindows) "clang-format.exe" else "clang-format"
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
            val executable = if (isWindows) "vcpkg.exe" else "vcpkg"
            if (!directory.resolve(executable).canExecute()) {
                throw GradleException("vcpkg.root 缺少可执行 $executable：$path")
            }
            directory.absoluteFile
        }
    }

    /** What Cargo and the cc crate need to build for aarch64-linux-android. */
    val androidCargoEnvironment: Map<String, String>
        get() = mapOf(
            "CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER" to androidClang.absolutePath,
            "CC_aarch64_linux_android" to androidClang.absolutePath,
            "CXX_aarch64_linux_android" to androidClangxx.absolutePath,
            "AR_aarch64_linux_android" to llvmAr.absolutePath,
        )

    /** Builds a deduplicated PATH with [extraDirectories] ahead of the ambient build PATH. */
    fun pathWith(extraDirectories: List<String> = emptyList()): String {
        val ambient = parameters.ambientPath.get()
            .split(File.pathSeparator)
            .filter { it.isNotEmpty() }
        return (extraDirectories.filter { it.isNotEmpty() } + ambient)
            .distinct()
            .joinToString(File.pathSeparator)
    }

    private fun resolveManaged(
        name: String,
        versionArgs: List<String>,
        satisfies: (String) -> Boolean,
        spec: () -> ToolArchive.Spec,
    ): String {
        declaredOverride(name)?.let { return it }
        findOnHost(name)?.let { candidate ->
            val output = captureOutput(listOf(candidate) + versionArgs)
            if (output != null && satisfies(output)) return candidate
        }
        return ToolArchive.provision(toolchainCacheDir, spec()).absolutePath
    }

    private fun resolveHostOnly(name: String): String =
        declaredOverride(name) ?: findOnHost(name) ?: throw GradleException(
            "未找到 $name：local.properties 的 $name.bin、构建 PATH 与登录 shell 都没有可执行文件。" +
                "从 Finder 启动的 IDE 看不到 Homebrew/rustup 的目录，可在 local.properties 写 " +
                "$name.bin=/绝对路径。",
        )

    private fun declaredOverride(name: String): String? {
        val declared = parameters.localProperties.get()["$name.bin"]?.takeIf { it.isNotBlank() }
            ?: return null
        val binary = File(declared)
        if (!binary.canExecute()) throw GradleException("$name.bin 不是可执行的 $name：$declared")
        return binary.absolutePath
    }

    private fun findOnHost(name: String): String? {
        val names = if (isWindows) listOf("$name.exe", "$name.cmd", "$name.bat") else listOf(name)
        for (directory in parameters.ambientPath.get().split(File.pathSeparator)) {
            if (directory.isEmpty()) continue
            for (candidate in names) {
                val binary = File(directory, candidate)
                if (binary.canExecute()) return binary.absolutePath
            }
        }
        if (isWindows) return null
        val shell =
            listOf("/bin/zsh", "/bin/sh").firstOrNull { File(it).canExecute() } ?: return null
        val output = captureOutput(listOf(shell, "-lc", "command -v $name")) ?: return null
        return output.lineSequence().map { it.trim() }
            .lastOrNull { it.startsWith("/") && File(it).canExecute() }
    }

    private fun captureOutput(command: List<String>): String? {
        val output = providers.exec {
            commandLine(command)
            isIgnoreExitValue = true
        }
        return if (output.result.get().exitValue == 0) output.standardOutput.asText.get() else null
    }

    private fun goVersionSatisfies(versionOutput: String): Boolean {
        val match = Regex("""go(\d+)\.(\d+)(?:\.(\d+))?""").find(versionOutput) ?: return false
        val actual = listOf(
            match.groupValues[1].toInt(),
            match.groupValues[2].toInt(),
            match.groupValues[3].ifEmpty { "0" }.toInt(),
        )
        val required = ToolArchive.GO_VERSION.split('.').map { it.toInt() }
        for (i in 0 until 3) {
            if (actual[i] != required[i]) return actual[i] > required[i]
        }
        return true
    }

    private fun nodeVersionSatisfies(versionOutput: String): Boolean {
        val major = Regex("""v(\d+)\.""").find(versionOutput)?.groupValues?.get(1)?.toIntOrNull()
            ?: return false
        return major >= ToolArchive.NODE_MIN_MAJOR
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
