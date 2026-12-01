import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GoExec

plugins {
    base
    id("rosetta.toolchain")
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.jetbrains.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.serialization) apply false
    alias(libs.plugins.ksp) apply false
    alias(libs.plugins.protobuf) apply false
}

val ktlint = configurations.create("ktlint") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named(Usage.JAVA_RUNTIME))
    attributes.attribute(Bundling.BUNDLING_ATTRIBUTE, objects.named(Bundling.SHADOWED))
}
dependencies {
    ktlint(libs.ktlint.cli) { isTransitive = false }
}

val kotlinSources = fileTree(rootDir) {
    include("*.gradle.kts", "**/build.gradle.kts", "**/settings.gradle.kts", "**/src/**/*.kt")
    exclude("3rdparty/**", ".*/**", "**/build/**", "**/target/**")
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

// 根 workspace 的格式与工具 crate；shim、xta64、winsys 的 Clippy 归各自项目。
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
        "--exclude", "shim", "--exclude", "xta64",
        "--exclude", "winsys", "--exclude", "winsys-platform", "--exclude", "winsys-window",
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
    dependsOn(rustChecks, ":shim:clippy", ":xta64:clippy", ":winsys:clippy")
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
    dependsOn(":core:generateGoSources", ":core:buildRose")
    workingDir = file("tools/device")
    args("run", ".")
    doFirst {
        val tools = toolchain.get()
        environment(tools.androidCargoEnvironment)
        environment("ANDROID_NDK_BIN", tools.ndkBin.absolutePath)
        environment("GO", tools.go)
    }
}

tasks.register<GoExec>("deviceToolTest") {
    group = "verification"
    description = "Run the host tests of the device tool: baseline judging and comparison."
    workingDir = file("tools/device")
    args("test", "./...")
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
    description = "Check Kotlin/Android, Go and Rust and run host tests; no device tests."
    dependsOn("ktlintCheck", rustLint, ":core:goLint", ":core:goTest", ":shim:cargoTest")
    dependsOn(":app:lintDebug", ":core:lintDebug", ":proto:lintDebug", ":uds:lintDebug")
    dependsOn(":ksp:test", ":core:testDebugUnitTest", ":uds:testDebugUnitTest", "deviceToolTest")
}

tasks.named("check") { dependsOn("qualityCheck") }
