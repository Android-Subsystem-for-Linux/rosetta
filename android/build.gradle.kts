import buildlogic.bazel.BazelBundleTask

plugins {
    base
    id("build.bazel.toolchain")
    id("build.android.library") apply false
    id("build.hilt") apply false
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.android.test) apply false
    alias(libs.plugins.androidx.baselineprofile) apply false
    alias(libs.plugins.hilt) apply false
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

dependencies {
    ktlint(libs.ktlint.cli) { isTransitive = false }
}

fun registerNativeBundle(
    taskName: String,
    variant: String,
    config: String,
    vararg bundleTargets: String,
) = tasks.register<BazelBundleTask>(taskName) {
    group = "build"
    description = "Sync the Bazel $variant native bundle into Gradle."
    BazelBundleTask.configure(this, project, rootDir.parentFile)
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

val editorConfig = rootDir.parentFile.resolve(".editorconfig")
val kotlinSources = fileTree(rootDir) {
    include("*.gradle.kts", "**/build.gradle.kts", "**/settings.gradle.kts", "**/src/**/*.kt")
    exclude(".*/**", "**/build/**")
}

tasks.register<JavaExec>("ktlintCheck") {
    group = "verification"
    description = "Lint handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    inputs.files(providers.provider { kotlinSources.files }, editorConfig)
    doFirst {
        args(
            listOf("--editorconfig=${editorConfig.absolutePath}") +
                kotlinSources.files.sorted().map { it.absolutePath },
        )
    }
}

tasks.register<JavaExec>("ktlintFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin and Gradle scripts."
    classpath = ktlint
    mainClass.set("com.pinterest.ktlint.Main")
    doFirst {
        args(
            listOf("--editorconfig=${editorConfig.absolutePath}", "--format") +
                kotlinSources.files.sorted().map { it.absolutePath },
        )
    }
}

tasks.register("qualityFormat") {
    group = "formatting"
    description = "Format handwritten Kotlin and Gradle scripts."
    dependsOn("ktlintFormat")
}

tasks.register("qualityCheck") {
    group = "verification"
    description = "Check handwritten Kotlin/Android sources and run JVM unit tests."
    dependsOn("ktlintCheck", ":devtools:check")
    dependsOn(
        ":app:lintDebug",
        ":worker:runtime:lintDebug",
        ":startup:core:lintDebug",
        ":startup:hilt:lintDebug",
        ":sys:audio:lintDebug",
        ":sys:display:lintDebug",
        ":sys:core:lintDebug",
        ":proto:lintDebug",
        ":uds:lintDebug",
        ":devtools:lintDebug",
    )
    dependsOn(
        gradle.includedBuild("build-logic").task(":remote-cache:test"),
        ":baselineprofile:compileNonMinifiedReleaseKotlin",
        ":worker:ksp:test",
        ":startup:core:testDebugUnitTest",
        ":startup:ksp:test",
        ":sys:core:testDebugUnitTest",
        ":sys:display:testDebugUnitTest",
    )
}

tasks.named("check") { dependsOn("qualityCheck") }
