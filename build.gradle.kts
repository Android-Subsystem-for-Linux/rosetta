import java.util.Properties
import org.gradle.api.tasks.options.Option

plugins {
    base
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.jetbrains.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.serialization) apply false
    alias(libs.plugins.ksp) apply false
    alias(libs.plugins.protobuf) apply false
}

// 外部工具先在 local.properties 声明（与 sdk.dir 同层），缺失再按构建 PATH、登录 shell 自动发现。
// 从 Finder 启动的 IDE 与它拉起的 daemon 继承 launchd 的最小 PATH，看不到 Homebrew/rustup 的目录。
val declaredTools = Properties().apply {
    val file = file("local.properties")
    if (file.isFile) file.reader().use { load(it) }
}

fun resolveTool(name: String): String {
    val declared = declaredTools.getProperty("$name.bin")?.takeIf { it.isNotBlank() }
    if (declared != null) {
        val binary = File(declared)
        if (!binary.canExecute()) throw GradleException("$name.bin 不是可执行的 $name：$declared")
        return binary.absolutePath
    }
    val names = if (File.separatorChar == '\\') listOf("$name.exe", "$name.bat") else listOf(name)
    val directories = providers.environmentVariable("PATH").orNull.orEmpty()
        .split(File.pathSeparator)
        .filter { it.isNotEmpty() }
    for (directory in directories) {
        for (candidate in names) {
            val binary = File(directory, candidate)
            if (binary.canExecute()) return binary.absolutePath
        }
    }
    val shell = listOf("/bin/zsh", "/bin/sh").firstOrNull { File(it).canExecute() }
    val probed = shell?.let {
        providers.exec {
            commandLine(it, "-lc", "command -v $name")
            isIgnoreExitValue = true
        }.standardOutput.asText.get()
    }
    probed?.lineSequence()?.map { it.trim() }?.lastOrNull { it.startsWith("/") }?.let { path ->
        val binary = File(path)
        if (binary.canExecute()) return binary.absolutePath
    }
    throw GradleException(
        "未找到 $name：local.properties 的 $name.bin、构建 PATH 与登录 shell 都没有可执行文件。" +
            "从 Finder 启动的 IDE 看不到 Homebrew/rustup 的目录，可在 local.properties 写 " +
            "$name.bin=/绝对路径。",
    )
}

// 与 AGP 相同，先取 local.properties 的 sdk.dir，再取 ANDROID_HOME。
val androidSdk = File(
    declaredTools.getProperty("sdk.dir") ?: providers.environmentVariable("ANDROID_HOME").orNull
        ?: throw GradleException("未找到 Android SDK：local.properties 的 sdk.dir 与 ANDROID_HOME 都未设置"),
)

// shim 的 AGP 构建、xta64 的 Box64 构建与 docker-init (tini) 共用 SDK 里同一版 CMake 及其自带的 Ninja。
val cmakeBin = androidSdk.resolve("cmake/${providers.gradleProperty("cmakeVersion").get()}/bin")
if (!cmakeBin.resolve("ninja").canExecute()) throw GradleException("缺少 SDK CMake：$cmakeBin")

val goBin = resolveTool("go")
val cargoBin = resolveTool("cargo")
val npxBin = resolveTool("npx")
val ambientPath = providers.environmentVariable("PATH").orNull.orEmpty()
extra["goBin"] = goBin
extra["cargoBin"] = cargoBin
extra["npxBin"] = npxBin
extra["cmakeBin"] = cmakeBin.resolve("cmake").absolutePath
val toolPath = listOf(File(goBin).parent, File(cargoBin).parent, File(npxBin).parent, cmakeBin.path)
    .distinct()
    .joinToString(File.pathSeparator) +
    if (ambientPath.isEmpty()) "" else File.pathSeparator + ambientPath
extra["toolPath"] = toolPath

// 所有 Android 模块共用一套 Lint 口径：警告即错误，依赖与 SDK 的升级提示只作信息；
// 产品只交付 arm64，不检查 ChromeOS 的 ABI 支持。
subprojects {
    for (plugin in listOf("com.android.application", "com.android.library")) {
        plugins.withId(plugin) {
            extensions.getByType<com.android.build.api.dsl.CommonExtension>().lint.apply {
                abortOnError = true
                warningsAsErrors = true
                checkTestSources = true
                disable += "ChromeOsAbiSupport"
                informational += setOf(
                    "GradleDependency",
                    "NewerVersionAvailable",
                    "AndroidGradlePluginVersion",
                    "OldTargetApi",
                )
            }
        }
    }
}

val ktlint = configurations.create("ktlint") {
    attributes.attribute(
        org.gradle.api.attributes.Usage.USAGE_ATTRIBUTE,
        objects.named(org.gradle.api.attributes.Usage.JAVA_RUNTIME),
    )
    attributes.attribute(
        org.gradle.api.attributes.Bundling.BUNDLING_ATTRIBUTE,
        objects.named(org.gradle.api.attributes.Bundling.SHADOWED),
    )
}
dependencies {
    ktlint(libs.ktlint.cli) { isTransitive = false }
}

val kotlinSources = fileTree(rootDir) {
    include("*.gradle.kts", "**/src/**/*.kt", "**/build.gradle.kts")
    exclude("third_party/**", ".*/**", "**/build/**", "**/target/**")
}

tasks.register<JavaExec>("ktlintCheck") {
    group = "verification"
    description = "Lint handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    inputs.files(providers.provider { kotlinSources.files }, file(".editorconfig"))
    doFirst { args(kotlinSources.files.sorted().map { it.absolutePath }) }
}

tasks.register<JavaExec>("ktlintFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    doFirst { args(listOf("--format") + kotlinSources.files.sorted().map { it.absolutePath }) }
}

// Rust 的 Android 目标需要 NDK 的 clang。
val ndkPrebuilt = providers.provider {
    val ndk = androidSdk.resolve("ndk/${providers.gradleProperty("ndkVersion").get()}")
    File(ndk, "toolchains/llvm/prebuilt").listFiles()?.singleOrNull { it.isDirectory }
        ?: throw GradleException("缺少 Android NDK：$ndk")
}
val winsysAndroidBuild = file("winsys/build/android-arm64")
val configureWinsysAndroidRenderer = tasks.register<Exec>("configureWinsysAndroidRenderer") {
    group = "build"
    description = "Configure the ARM64 gfxstream host with the application's Android minimum API."
    environment("PATH", toolPath)
    val ndk = androidSdk.resolve("ndk/${providers.gradleProperty("ndkVersion").get()}")
    val minSdk = providers.gradleProperty("androidMinSdk").get()
    commandLine(
        cmakeBin.resolve("cmake"), "-S", file("winsys"), "-B", winsysAndroidBuild, "-G", "Ninja",
        "-DCMAKE_MAKE_PROGRAM=${cmakeBin.resolve("ninja")}",
        "-DCMAKE_TOOLCHAIN_FILE=${ndk.resolve("build/cmake/android.toolchain.cmake")}",
        "-DANDROID_ABI=arm64-v8a", "-DANDROID_PLATFORM=android-$minSdk",
        "-DCMAKE_BUILD_TYPE=Release",
    )
}
tasks.register<Exec>("winsysAndroidRenderer") {
    group = "build"
    description = "Build the optional Android gfxstream host for winsys."
    dependsOn(configureWinsysAndroidRenderer)
    environment("PATH", toolPath)
    commandLine(cmakeBin.resolve("cmake"), "--build", winsysAndroidBuild)
}
val a64bench = "tests/bench/a64bench/Cargo.toml"

fun cargo(name: String, description: String, arguments: String, android: Boolean = false) =
    tasks.register<Exec>(name) {
        group = "verification"
        this.description = description
        environment("PATH", toolPath)
        environment("GO", goBin)
        if (android) {
            doFirst {
                val bin = ndkPrebuilt.get().resolve("bin")
                val clang = bin.resolve("aarch64-linux-android26-clang").absolutePath
                environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", clang)
                environment("CC_aarch64_linux_android", clang)
                environment("AR_aarch64_linux_android", bin.resolve("llvm-ar").absolutePath)
            }
        }
        commandLine(listOf(cargoBin) + arguments.split(" "))
    }

val clippy = "--locked --all-targets -- -D warnings"
val linuxHost = providers.systemProperty("os.name").get() == "Linux"
val toolsPackages = if (linuxHost) {
    "--workspace --exclude shim --exclude xta64 --exclude winsys --exclude winsys-platform --exclude winsys-window"
} else {
    "--workspace --exclude shim --exclude xta64"
}
val rustChecks = listOf(
    cargo("rustFormatCheck", "Check Rust formatting.", "fmt --all --check"),
    cargo(
        "a64benchFormatCheck",
        "Check a64bench formatting.",
        "fmt --all --check --manifest-path $a64bench",
    ),
    cargo("clippyShimHost", "Clippy for shim on the host.", "clippy --package shim $clippy"),
    cargo(
        "clippyShimAndroid",
        "Clippy for shim on Android arm64.",
        "clippy --package shim --target aarch64-linux-android $clippy",
        android = true,
    ),
    // xta64 是 guest 内的 aarch64 Linux 程序；构建脚本同时验证 Box64 绑定与 CMake 接入。
    cargo(
        "clippyXta64",
        "Clippy for the xta64 guest loader.",
        "clippy --package xta64 --profile xta64 --features loader --target aarch64-unknown-linux-gnu $clippy",
    ),
    cargo(
        "clippyTools",
        "Clippy for the workspace tools.",
        "clippy $toolsPackages $clippy",
    ),
    cargo(
        "clippyA64bench",
        "Clippy for the a64bench guest benchmark.",
        "clippy --manifest-path $a64bench --target aarch64-unknown-linux-musl $clippy",
    ),
)
val winsysLintDir = file("winsys/build/lint")
val configureWinsysLint = tasks.register<Exec>("configureWinsysLint") {
    environment("PATH", toolPath)
    commandLine(
        cmakeBin.resolve("cmake"),
        "-S",
        file("winsys"),
        "-B",
        winsysLintDir,
        "-G",
        "Ninja",
        "-DBUILD_TESTING=OFF",
    )
}
val clippyWinsys = tasks.register<Exec>("clippyWinsys") {
    group = "verification"
    description = "Check the Linux window libraries against their pinned gfxstream SDK."
    dependsOn(configureWinsysLint)
    environment("PATH", toolPath)
    commandLine(cmakeBin.resolve("cmake"), "--build", winsysLintDir, "--target", "winsys-clippy")
}
val rustLint = tasks.register("rustLint") {
    group = "verification"
    description =
        "Check Rust formatting and Clippy diagnostics for every target the product builds."
    dependsOn(rustChecks)
    if (linuxHost) dependsOn(clippyWinsys)
}

val rustFormats = listOf(
    cargo("rustFormatWorkspace", "Format the Cargo workspace.", "fmt --all"),
    cargo("rustFormatA64bench", "Format a64bench.", "fmt --all --manifest-path $a64bench"),
)
rustFormats.forEach { task -> task.configure { group = "formatting" } }
val rustFormat = tasks.register("rustFormat") {
    group = "formatting"
    description = "Format Rust sources."
    dependsOn(rustFormats)
}

// 设备测试与诊断的唯一入口：tools/device 构建输入并经 adb 运行，NDK 工具链由这里提供。
tasks.register<GoRun>("device") {
    group = "verification"
    description = "Run a device test: ./gradlew device --args='COMMAND [flags]'."
    dependsOn(":core:generateGoSources", ":core:buildRunsc")
    workingDir = file("tools/device")
    environment("PATH", toolPath)
    environment("GO", goBin)
    executable = goBin
    doFirst {
        val bin = ndkPrebuilt.get().resolve("bin")
        val clang = bin.resolve("aarch64-linux-android26-clang").absolutePath
        environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", clang)
        environment("CC_aarch64_linux_android", clang)
        environment("AR_aarch64_linux_android", bin.resolve("llvm-ar").absolutePath)
        environment("ANDROID_NDK_BIN", bin.absolutePath)
    }
}

tasks.register<Exec>("deviceToolTest") {
    group = "verification"
    description = "Run the host tests of the device tool: baseline judging and comparison."
    workingDir = file("tools/device")
    environment("PATH", toolPath)
    commandLine(goBin, "test", "./...")
}

tasks.register<GoRun>("systrapSync") {
    group = "gvisor"
    description = "Audit or merge the systrap copy: --args='diff | merge OLD NEW'."
    workingDir = file("tools/systrap-sync")
    executable = goBin
}

tasks.register("qualityFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin, Gradle scripts, Go and Rust sources."
    dependsOn("ktlintFormat", ":core:goFormat", rustFormat)
}

tasks.register("qualityCheck") {
    group = "verification"
    description = "Check Kotlin/Android, Go and Rust and run host tests; no device tests."
    dependsOn("ktlintCheck", rustLint, ":core:goLint", ":core:goTest", ":shim:cargoTest")
    dependsOn(
        ":app:lintDebug",
        ":core:lintDebug",
        ":proto:lintDebug",
    )
    dependsOn(
        ":ksp:test",
        ":core:testDebugUnitTest",
        "deviceToolTest",
    )
}

tasks.named("check") { dependsOn("qualityCheck") }

/** Runs `go run .` in workingDir with the words of --args. */
abstract class GoRun : Exec() {
    @get:Input
    @get:Option(option = "args", description = "Arguments for the Go program.")
    abstract val commandArguments: Property<String>

    init {
        commandArguments.convention("")
    }

    override fun exec() {
        args(listOf("run", ".") + split(commandArguments.get()))
        super.exec()
    }

    /** Splits like a shell: whitespace separates words, single or double quotes group them. */
    private fun split(line: String): List<String> {
        val words = mutableListOf<String>()
        val word = StringBuilder()
        var quote: Char? = null
        var started = false
        for (c in line) {
            when {
                quote != null && c == quote -> quote = null

                quote != null -> word.append(c)

                c == '\'' || c == '"' -> {
                    quote = c
                    started = true
                }

                c.isWhitespace() -> {
                    if (started) words += word.toString()
                    word.clear()
                    started = false
                }

                else -> {
                    word.append(c)
                    started = true
                }
            }
        }
        if (quote != null) throw GradleException("--args 有未闭合的引号：$line")
        if (started) words += word.toString()
        return words
    }
}
