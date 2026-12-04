import buildlogic.conventions.GeneratedDirectory

plugins {
    id("build.android.library")
    alias(libs.plugins.ksp)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath，parcelize 插件按裸 id 应用（不带版本）。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

android {
    namespace = "com.github.rosetta.sys.core"

    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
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

    api(project(":worker:runtime"))
    api(project(":proto")) // AIDL exposes generated types as Envelope arguments.

    implementation(libs.androidx.annotation)
    implementation(libs.kotlinx.coroutines.core)
    // UniFFI uses JNA only when an executor initializes its native binding.
    implementation(variantOf(libs.jna) { artifactType("aar") })
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)

    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
}

// libgojni.so、libshim.so、gobind Java 桩、shim UniFFI Kotlin 绑定、consumer ProGuard 规则
// 与客体核心资产（mnt/{sysroot,docker,xta64}）均由根 Bazel（//bazel/bundle:android）交付。
androidComponents.onVariants { variant ->
    val cap = variant.name.replaceFirstChar { it.uppercaseChar() }
    val bundle = if (variant.buildType == "release") {
        bazelNativeBundleRelease
    } else {
        bazelNativeBundleDebug
    }

    val jni = tasks.register<GeneratedDirectory>("stage${cap}CoreJni") {
        group = "build"
        description = "Stage ${variant.name} core/shim JNI libraries from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/core/jniLibs")
                }
            },
        )
    }
    variant.sources.jniLibs?.addGeneratedSourceDirectory(
        jni,
        GeneratedDirectory::outputDirectory,
    )

    val gobindJava = tasks.register<GeneratedDirectory>("stage${cap}GobindJava") {
        group = "build"
        description = "Stage ${variant.name} gobind Java sources from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/core/java")
                }
            },
        )
    }
    variant.sources.java?.addGeneratedSourceDirectory(
        gobindJava,
        GeneratedDirectory::outputDirectory,
    )

    val shimKotlin = tasks.register<GeneratedDirectory>("stage${cap}ShimKotlin") {
        group = "build"
        description = "Stage ${variant.name} shim UniFFI Kotlin bindings from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/core/kotlin")
                }
            },
        )
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        shimKotlin,
        GeneratedDirectory::outputDirectory,
    )

    val assets = tasks.register<GeneratedDirectory>("stage${cap}CoreAssets") {
        group = "build"
        description = "Stage ${variant.name} core guest assets from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/core/assets")
                }
            },
        )
    }
    variant.sources.assets?.addGeneratedSourceDirectory(
        assets,
        GeneratedDirectory::outputDirectory,
    )

    val proguard = tasks.register<Copy>("stage${cap}GobindProguard") {
        group = "build"
        description = "Stage ${variant.name} gobind consumer ProGuard rules from Bazel."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("sys/core/proguard/gobind-consumer.pro")
                }
            },
        )
        into(layout.buildDirectory.dir("gobind/${variant.name}/rules"))
    }
    variant.consumerProguardFiles.add(
        proguard.map {
            layout.buildDirectory.file("gobind/${variant.name}/rules/gobind-consumer.pro").get()
        },
    )
}
