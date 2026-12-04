import buildlogic.conventions.GeneratedDirectory

plugins {
    id("build.android.library")
    alias(libs.plugins.kotlin.serialization)
}

android {
    namespace = "com.github.rosetta.devtools"
}

val bazelNativeBundleDebugDep = configurations.dependencyScope("bazelNativeBundleDebugDep")
val bazelNativeBundleDebug = configurations.resolvable("bazelNativeBundleDebug") {
    extendsFrom(bazelNativeBundleDebugDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("bazel-native-bundle-debug"))
}

val bazelNativeBundleReleaseDep = configurations.dependencyScope("bazelNativeBundleReleaseDep")
val bazelNativeBundleRelease = configurations.resolvable("bazelNativeBundleRelease") {
    extendsFrom(bazelNativeBundleReleaseDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("bazel-native-bundle-release"))
}

dependencies {
    bazelNativeBundleDebugDep(project(":"))
    bazelNativeBundleReleaseDep(project(":"))

    // Android 侧的 CLI 接入：Provider、runsc 会话与命令适配只经 :sys:core 的公开 AIDL。
    implementation(project(":sys:core"))
    implementation(project(":proto"))
    implementation(libs.grpc.okhttp)
    implementation(libs.kotlinx.coroutines.core)
    implementation(libs.kotlinx.serialization.json)
}

// 宿主 CLI Fat APE 由根 Bazel（//host/devtools:devtools）构建，经双核交接面按变体同步为 APK 资产。
androidComponents.onVariants { variant ->
    val cap = variant.name.replaceFirstChar { it.uppercaseChar() }
    val bundle = if (variant.buildType == "release") {
        bazelNativeBundleRelease
    } else {
        bazelNativeBundleDebug
    }
    val stageHostAssets = tasks.register<GeneratedDirectory>("stage${cap}HostAssets") {
        group = "build"
        description = "Stage the ${variant.name} Bazel Fat APE as APK asset host/devtools."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("devtools/assets")
                }
            },
        )
    }
    variant.sources.assets?.addGeneratedSourceDirectory(
        stageHostAssets,
        GeneratedDirectory::outputDirectory,
    )
}
