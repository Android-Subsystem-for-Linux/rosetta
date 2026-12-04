import buildlogic.conventions.GeneratedDirectory

plugins {
    id("build.android.library")
    alias(libs.plugins.ksp)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath，parcelize 插件按裸 id 应用（不带版本）。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

android {
    namespace = "com.github.rosetta.sys.audio"
    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
    }
    buildFeatures { aidl = true }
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

    implementation(project(":worker:runtime"))
    implementation(libs.androidx.annotation)
    implementation(variantOf(libs.jna) { artifactType("aar") })
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
}

// 嵌入式 PulseAudio 4 个动态库、librosetta_audio.so、UniFFI Kotlin 绑定、客体音频配置
// 与许可文本均由根 Bazel（//bazel/bundle:android）一次性交付。
androidComponents.onVariants { variant ->
    val cap = variant.name.replaceFirstChar { it.uppercaseChar() }
    val bundle = if (variant.buildType == "release") {
        bazelNativeBundleRelease
    } else {
        bazelNativeBundleDebug
    }

    val jni = tasks.register<GeneratedDirectory>("stage${cap}AudioJni") {
        group = "build"
        description = "Stage ${variant.name} audio JNI libraries from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/audio/jniLibs")
                }
            },
        )
    }
    variant.sources.jniLibs?.addGeneratedSourceDirectory(
        jni,
        GeneratedDirectory::outputDirectory,
    )

    val bindings = tasks.register<GeneratedDirectory>("stage${cap}UniFFIBindings") {
        group = "build"
        description = "Stage ${variant.name} audio UniFFI Kotlin bindings from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/audio/kotlin")
                }
            },
        )
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        bindings,
        GeneratedDirectory::outputDirectory,
    )

    val assets = tasks.register<GeneratedDirectory>("stage${cap}AudioAssets") {
        group = "build"
        description = "Stage ${variant.name} guest audio configs and notices from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/audio/assets")
                }
            },
        )
    }
    variant.sources.assets?.addGeneratedSourceDirectory(
        assets,
        GeneratedDirectory::outputDirectory,
    )
}
