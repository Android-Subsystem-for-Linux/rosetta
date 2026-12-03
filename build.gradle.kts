import com.github.rosetta.gradle.BazelBuildLock
import com.github.rosetta.gradle.BazelBundleTask
import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GoExec
import com.github.rosetta.gradle.PrepareVcpkg
import com.github.rosetta.gradle.Toolchain

plugins {
    base
    id("rosetta.toolchain")
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.jetbrains.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.compose) apply false
    alias(libs.plugins.kotlin.serialization) apply false
    alias(libs.plugins.ksp) apply false
    alias(libs.plugins.protobuf) apply false
}

val ktlint = configurations.create("ktlint") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named(Usage.JAVA_RUNTIME))
    attributes.attribute(Bundling.BUNDLING_ATTRIBUTE, objects.named(Bundling.SHADOWED))
}

val vcpkgCommit = libs.versions.vcpkg.get()
val vcpkgArchiveSha256 = "694134493f6a6776ee1569f84c1d8919c7f2d180a261d9555a0bbb918d0a1457"

val vcpkgRegistryDist = configurations.dependencyScope("vcpkgRegistryDist")
val vcpkgRegistryArchive = configurations.resolvable("vcpkgRegistryArchive") {
    extendsFrom(vcpkgRegistryDist.get())
    isTransitive = false
}

dependencies {
    ktlint(libs.ktlint.cli) { isTransitive = false }
    vcpkgRegistryDist(libs.vcpkg.registry) {
        artifact {
            type = "tar.gz"
            extension = "tar.gz"
        }
    }
}

val prepareVcpkg = tasks.register<PrepareVcpkg>("prepareVcpkg") {
    group = "build"
    description = "Verify and bootstrap the pinned vcpkg registry and host binary."
    registryArchive.from(vcpkgRegistryArchive)
    registrySha256.set(vcpkgArchiveSha256)
    outputDirectory.set(layout.buildDirectory.dir("vcpkg/$vcpkgCommit"))
    stampFile.set(layout.buildDirectory.file("vcpkg/$vcpkgCommit.stamp"))
}

configurations.consumable("vcpkgRoot") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
    outgoing.artifact(prepareVcpkg.flatMap { it.stampFile })
}

fun registerNativeBundle(
    taskName: String,
    variant: String,
    config: String,
    vararg bundleTargets: String,
) = tasks.register<BazelBundleTask>(taskName) {
    group = "build"
    description = "Sync the Bazel $variant native bundle into Gradle."
    Toolchain.attach(this, toolchain)
    val lock = BazelBuildLock.register(project)
    bazelLock.set(lock)
    usesService(lock)
    workspacePath.set(rootDir.absolutePath)
    bazelConfig.set(config)
    targets.addAll(*bundleTargets)
    outputDirectory.set(layout.buildDirectory.dir("native-bundle/$variant"))
}

val syncNativeBundleDebug = registerNativeBundle(
    "syncNativeBundleDebug",
    "debug",
    "android_debug",
    "//bazel/bundle:android",
    "//bazel/bundle:android_test",
)

val syncNativeBundleRelease = registerNativeBundle(
    "syncNativeBundleRelease",
    "release",
    "android_release",
    "//bazel/bundle:android",
)

configurations.consumable("bazelNativeBundleDebug") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("bazel-native-bundle-debug"))
    outgoing.artifact(syncNativeBundleDebug.flatMap { it.outputDirectory })
}

configurations.consumable("bazelNativeBundleRelease") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("bazel-native-bundle-release"))
    outgoing.artifact(syncNativeBundleRelease.flatMap { it.outputDirectory })
}

val kotlinSources = fileTree(rootDir) {
    include("*.gradle.kts", "**/build.gradle.kts", "**/settings.gradle.kts", "**/src/**/*.kt")
    exclude("3rdparty/**", ".*/**", "bazel-*/**", "**/build/**", "**/target/**")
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

// 根 workspace 的格式与工具 crate；audiosys、shim、xta64、winsys 的 Clippy 归各自项目。
val a64bench = "tests/bench/a64bench/Cargo.toml"
val clippy = listOf("--locked", "--all-targets", "--", "-D", "warnings")
fun cargo(name: String, description: String, vararg arguments: String) =
    tasks.register<CargoExec>(name) {
        group = "verification"
        this.description = description
        args(*arguments)
    }

val rustChecks = listOf(
    cargo("rustFormatCheck", "Check Rust formatting.", "fmt", "--all", "--check"),
    cargo(
        "a64benchFormatCheck",
        "Check a64bench formatting.",
        "fmt",
        "--all",
        "--check",
        "--manifest-path",
        a64bench,
    ),
    cargo(
        "clippyTools",
        "Clippy for the workspace tools.",
        "clippy", "--workspace",
        "--exclude", "rosetta-audio",
        "--exclude", "rosetta-display",
        "--exclude", "shim", "--exclude", "xta64",
        "--exclude", "winsys", "--exclude", "winsys-platform",
        "--exclude", "winsys-window", "--exclude", "wlroots-rosetta",
        *clippy.toTypedArray(),
    ),
    cargo(
        "clippyA64bench",
        "Clippy for the a64bench guest benchmark.",
        "clippy",
        "--manifest-path",
        a64bench,
        "--target",
        "aarch64-unknown-linux-musl",
        *clippy.toTypedArray(),
    ),
)
val rustLint = tasks.register("rustLint") {
    group = "verification"
    description =
        "Check Rust formatting and Clippy diagnostics for every target the product builds."
    dependsOn(
        rustChecks,
        ":audiosys:clippy",
        ":displaysys:clippy",
        ":displaysys:hostTest",
        ":shim:clippy",
        ":xta64:clippy",
        ":winsys:clippy",
    )
}

val rustFormats = listOf(
    cargo("rustFormatWorkspace", "Format the Cargo workspace.", "fmt", "--all"),
    cargo("rustFormatA64bench", "Format a64bench.", "fmt", "--all", "--manifest-path", a64bench),
)
rustFormats.forEach { task -> task.configure { group = "formatting" } }
val rustFormat = tasks.register("rustFormat") {
    group = "formatting"
    description = "Format Rust sources."
    dependsOn(rustFormats)
}

// 设备测试与诊断的唯一入口：tools/device 构建输入并经 adb 运行，NDK 工具链由这里提供。
tasks.register<GoExec>("device") {
    group = "verification"
    description = "Run a device test: ./gradlew device --args='COMMAND [flags]'."
    dependsOn(":core:generateGoSources", syncNativeBundleDebug)
    workingDir = file("tools/device")
    args("run", ".")
    doFirst {
        val tools = toolchain.get()
        searchDirectories.addAll(
            File(tools.cargo).parent,
            File(tools.zig).parent,
            tools.cmake.parent,
        )
        environment(tools.androidCargoEnvironment)
        environment("ANDROID_NDK_BIN", tools.ndkBin.absolutePath)
        environment("LIBCLANG_PATH", tools.ndkLibClangDir.absolutePath)
        environment("XTA64_ZIG", tools.zig)
        environment("GO", tools.go)
    }
}

tasks.register<GoExec>("deviceToolTest") {
    group = "verification"
    description = "Run the host tests of the device tool: baseline judging and comparison."
    workingDir = file("tools/device")
    args("test", "./...")
}

tasks.register<GoExec>("devtoolsIntegrationTestCompile") {
    group = "verification"
    description = "Compile and run host-skippable checks for tests/devtools."
    workingDir = file("tests/devtools")
    environment("CGO_ENABLED", "0")
    args("test", "-count=1", "./...")
}

tasks.register<GoExec>("systrapSync") {
    group = "gvisor"
    description = "Audit or merge the systrap copy: --args='diff | merge OLD NEW'."
    workingDir = file("tools/systrap-sync")
    args("run", ".")
}

tasks.register("qualityFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin, Gradle scripts, Go and Rust sources."
    dependsOn("ktlintFormat", ":core:goFormat", rustFormat)
}

tasks.register("qualityCheck") {
    group = "verification"
    description = "Check Kotlin/Android, Go, Rust and C/C++ and run host tests; no device tests."
    dependsOn("ktlintCheck", rustLint, ":core:goLint", ":devtools:check", ":shim:cargoTest")
    dependsOn(
        ":app:lintDebug",
        ":audiosys:lintDebug",
        ":displaysys:lintDebug",
        ":core:lintDebug",
        ":arch:lintDebug",
        ":proto:lintDebug",
        ":uds:lintDebug",
        ":devtools:lintDebug",
    )
    dependsOn(
        ":ksp:test",
        ":core:testDebugUnitTest",
        "deviceToolTest",
        "devtoolsIntegrationTestCompile",
    )
}

tasks.named("check") { dependsOn("qualityCheck") }
