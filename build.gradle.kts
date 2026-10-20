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
    exclude("third_party/**", ".*/**", "**/build/**", "**/target/**", "a64shim/src/main/kotlin/**")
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
    dependsOn(":shim:check")
    dependsOn(
        ":app:lintDebug",
        ":workers:lintDebug",
        ":core:lintDebug",
        ":proto:lintDebug",
        ":a64shim:lintDebug",
        ":tests:dbt_fgs_probe:lintDebug",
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
