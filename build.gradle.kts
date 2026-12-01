import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GoExec
import com.github.rosetta.gradle.PrepareVcpkg
import java.util.Locale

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

val vcpkgCommit = "ed403b337098c6dab8fbdf4dfdba9ec89612eb27"
val vcpkgArchiveSha256 = "694134493f6a6776ee1569f84c1d8919c7f2d180a261d9555a0bbb918d0a1457"
val vcpkgToolRelease = "2026-11-30"
val hostOs = providers.systemProperty("os.name").get().lowercase(Locale.ROOT)
val hostArch = providers.systemProperty("os.arch").get().lowercase(Locale.ROOT)
val vcpkgToolArtifact = when {
    hostOs.contains("mac") -> "vcpkg-macos"
    hostOs.contains("linux") && hostArch in setOf("amd64", "x86_64") -> "vcpkg-glibc"
    hostOs.contains("linux") && hostArch in setOf("aarch64", "arm64") -> "vcpkg-glibc-arm64"
    hostOs.contains("windows") && hostArch in setOf("amd64", "x86_64") -> "vcpkg.exe"
    hostOs.contains("windows") && hostArch in setOf("aarch64", "arm64") -> "vcpkg-arm64.exe"
    else -> throw GradleException("不支持的 vcpkg 宿主平台：$hostOs/$hostArch")
}

/** 上游 vcpkg-tool 发布资产按平台各自的 SHA-512，资产名取自 [vcpkgToolArtifact]。 */
val vcpkgToolSha512ByArtifact = mapOf(
    "vcpkg-macos" to
        "ff607d31c90df66b79bed3c53eeb77caa414a6e3de56b64440dc179c85cdf8ef2811fecb4869165aaf41474b0ff634c1c1dde4e421fa96d2d907939a3ac40228",
    "vcpkg-glibc" to
        "2f108926a18c0c91950c16a61a1544fa17e712849f49af08fe9b98eb19402b8462cd8d9e4ec8c61cc54365860f6d68bc71493cdfc04229616f04982b3e9b7cd6",
    "vcpkg-glibc-arm64" to
        "b9c6b6e99a08d52384e2476a6b0cf423448b18af940229ae404c573681f0891b71eeb95e4aa9275e8a8e8b70cf003247424c8f1320ff80dc1fa35aa0cc464a26",
    "vcpkg.exe" to
        "d67bd2bdc929f9b66a610c8ff0c97b0703d6a10aa221999eadea5ff73e92822877c4643a421183497dcc45d7927327f7d62cbae93194ab32f5705107b04714d4",
    "vcpkg-arm64.exe" to
        "295cbacb665f1699b1d71dbba7073e46b50ed935b028643327667469bffc5e476e47d291a952948c841a31f045089b89b8cce9f91f77561a7459e31f3445c095",
)

// 校验和是手抄自上游发布页的常量。位数抄错要在配置期就失败，且每个平台都要校验：
// 只验当前平台的话，在 macOS 上提交的 linux 校验和错误要等 CI 下载比对才暴露。
fun requireChecksum(name: String, value: String, digits: Int) {
    require(value.length == digits && value.all { it in '0'..'9' || it in 'a'..'f' }) {
        "$name 应为 $digits 位小写十六进制，实际 ${value.length} 位：$value"
    }
}

vcpkgToolSha512ByArtifact.forEach { (artifact, checksum) ->
    requireChecksum(artifact, checksum, 128)
}
requireChecksum("vcpkg 注册表归档的 SHA-256", vcpkgArchiveSha256, 64)
val vcpkgToolSha512 = vcpkgToolSha512ByArtifact.getValue(vcpkgToolArtifact)

val vcpkgRegistryDist = configurations.dependencyScope("vcpkgRegistryDist")
val vcpkgRegistryArchive = configurations.resolvable("vcpkgRegistryArchive") {
    extendsFrom(vcpkgRegistryDist.get())
    isTransitive = false
}
val vcpkgToolDist = configurations.dependencyScope("vcpkgToolDist")
val vcpkgToolBinary = configurations.resolvable("vcpkgToolBinary") {
    extendsFrom(vcpkgToolDist.get())
    isTransitive = false
}

dependencies {
    ktlint(libs.ktlint.cli) { isTransitive = false }
    vcpkgRegistryDist("vcpkg:registry:$vcpkgCommit@tar.gz")
    vcpkgToolDist("vcpkg-tool:$vcpkgToolArtifact:$vcpkgToolRelease@bin")
}

val prepareVcpkg = tasks.register<PrepareVcpkg>("prepareVcpkg") {
    group = "build"
    description = "Verify and unpack the pinned vcpkg registry and host binary."
    registryArchive.from(vcpkgRegistryArchive)
    registrySha256.set(vcpkgArchiveSha256)
    toolBinary.from(vcpkgToolBinary)
    toolSha512.set(vcpkgToolSha512)
    outputDirectory.set(layout.buildDirectory.dir("vcpkg/$vcpkgCommit"))
    stampFile.set(layout.buildDirectory.file("vcpkg/$vcpkgCommit.stamp"))
}

configurations.consumable("vcpkgRoot") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
    outgoing.artifact(prepareVcpkg.flatMap { it.stampFile })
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
    dependsOn(":core:generateGoSources", ":rose:assemble", ":rose:linkTestApe")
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

tasks.register<GoExec>("roseIntegrationTestCompile") {
    group = "verification"
    description = "Compile and run host-skippable checks for tests/rose."
    workingDir = file("tests/rose")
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
    description = "Format handwritten Kotlin, Gradle scripts, Go, Rust and C/C++ sources."
    dependsOn("ktlintFormat", ":core:goFormat", rustFormat, ":rose:clangFormat")
}

tasks.register("qualityCheck") {
    group = "verification"
    description = "Check Kotlin/Android, Go, Rust and C/C++ and run host tests; no device tests."
    dependsOn("ktlintCheck", rustLint, ":core:goLint", ":rose:check", ":shim:cargoTest")
    dependsOn(":app:lintDebug", ":core:lintDebug", ":proto:lintDebug", ":uds:lintDebug")
    dependsOn(
        ":ksp:test",
        ":core:testDebugUnitTest",
        "deviceToolTest",
        "roseIntegrationTestCompile",
    )
}

tasks.named("check") { dependsOn("qualityCheck") }
