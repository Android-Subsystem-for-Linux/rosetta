import java.util.Properties

plugins {
    base
    alias(libs.plugins.detekt)
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.jetbrains.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.kapt) apply false
    alias(libs.plugins.android.legacy.kapt) apply false
    alias(libs.plugins.kotlin.compose.compiler) apply false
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

val goBin = resolveTool("go")
val cargoBin = resolveTool("cargo")
val ambientPath = providers.environmentVariable("PATH").orNull.orEmpty()
extra["goBin"] = goBin
extra["cargoBin"] = cargoBin
extra["toolPath"] = listOf(File(goBin).parent, File(cargoBin).parent).distinct()
    .joinToString(File.pathSeparator) +
    if (ambientPath.isEmpty()) "" else File.pathSeparator + ambientPath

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
    detektPlugins(project(":lint-rules"))
}

val kotlinSources = fileTree(rootDir) {
    include("*.gradle.kts", "**/src/**/*.kt", "**/build.gradle.kts")
    exclude("third_party/**", ".*/**", "**/build/**", "**/target/**")
}

detekt {
    buildUponDefaultConfig = true
    config.setFrom(file("config/detekt.yml"))
}
tasks.named<dev.detekt.gradle.Detekt>("detekt") {
    setSource(kotlinSources.filter { it.extension == "kt" })
}

tasks.register<JavaExec>("ktlintCheck") {
    group = "verification"
    description = "Lint handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    inputs.files(kotlinSources, file(".editorconfig"))
    doFirst { args(kotlinSources.files.sorted().map { it.absolutePath }) }
}

tasks.register<JavaExec>("ktlintFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    doFirst { args(listOf("--format") + kotlinSources.files.sorted().map { it.absolutePath }) }
}

tasks.register<Exec>("goLint") {
    group = "verification"
    description = "Check Go formatting and run golangci-lint for Android arm64."
    commandLine("bash", "ci/checks/native-quality.sh", "go")
}

tasks.register<Exec>("rustLint") {
    group = "verification"
    description = "Check Rust formatting and Clippy diagnostics."
    commandLine("bash", "ci/checks/native-quality.sh", "rust")
}

tasks.register<Exec>("nativeFormat") {
    group = "formatting"
    description = "Format Go and Rust sources."
    commandLine("bash", "ci/checks/native-quality.sh", "format")
}

tasks.register("qualityFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin, Gradle scripts, Go and Rust sources."
    dependsOn("ktlintFormat", "nativeFormat")
}

tasks.register("qualityCheck") {
    group = "verification"
    description = "Check architecture, Kotlin/Android, Go and Rust; no device baseline."
    dependsOn("detekt", "ktlintCheck", "goLint", "rustLint")
    dependsOn(":shim:check", ":xta64:check")
    dependsOn(
        ":app:lintDebug",
        ":workers:lintDebug",
        ":core:lintDebug",
        ":proto:lintDebug",
    )
    dependsOn(
        ":ksp:test",
        ":workers:testDebugUnitTest",
        ":lint-rules:test",
        ":lint-rules:androidLintTest",
        ":annotations:compileKotlin",
    )
}

tasks.named("check") { dependsOn("qualityCheck") }

// Android Lint resolves API calls through UAST, including compiler-generated members.
subprojects {
    for (androidPlugin in listOf("com.android.application", "com.android.library")) {
        pluginManager.withPlugin(androidPlugin) {
            dependencies.add("lintChecks", dependencies.project(mapOf("path" to ":lint-rules")))
        }
    }
}
