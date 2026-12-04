import buildlogic.conventions.GenerateSplashPortraits
import buildlogic.conventions.GeneratedDirectory
import com.android.build.api.artifact.SingleArtifact
import com.android.build.api.variant.HostTestBuilder

plugins {
    id("build.android.application")
    id("build.hilt")
    alias(libs.plugins.androidx.baselineprofile)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
}

android {
    namespace = "com.github.rosetta.app"

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        versionCode = 1
        versionName = "1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildFeatures { compose = true }
    // 每个 Worker 都是独立的 AMS 进程。dex 以不压缩、页对齐方式打包,ART
    // 直接映射 APK 内的 dex,每次进程出生不再解压数十 MB 的类文件。
    packaging {
        dex { useLegacyPackaging = false }
    }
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
    implementation(project(":startup:hilt"))
    implementation(project(":sys:core"))
    implementation(project(":sys:audio"))
    implementation(project(":sys:display"))
    implementation(project(":devtools"))
    implementation(project(":uds"))
    ksp(project(":startup:ksp"))
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.activity.ktx)
    implementation(libs.androidx.compose.foundation)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.core.splashscreen)
    implementation(libs.androidx.datastore.preferences)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.profileinstaller)
    implementation(libs.androidx.window)
    baselineProfile(project(":baselineprofile"))
    implementation(libs.geckoview)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.okhttp)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

baselineProfile {
    automaticGenerationDuringBuild = false
    dexLayoutOptimization = true
    mergeIntoMain = true
    // Compose AARs already ship their own official baseline-prof.txt (auto-merged by AGP);
    // excluding them keeps checked-in profiles lean and prevents startup DEX overflow.
    filter {
        exclude("androidx.compose.**")
    }
}

val repository = rootProject.layout.projectDirectory.dir("..")

// AGP 9.5+ registers Compose Preview runfiles tasks for every variant when compose = true;
// Android Studio Sync realizes all tasks and fails unless unit tests and Android resources are
// enabled on every variant (including release).
androidComponents.beforeVariants { variantBuilder ->
    variantBuilder.hostTests[HostTestBuilder.UNIT_TEST_TYPE]?.apply {
        enable = true
        includeAndroidResources = true
    }
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val bundle = if (variant.buildType == "debug") {
        bazelNativeBundleDebug
    } else {
        bazelNativeBundleRelease
    }
    val stageArcaneAssets = tasks.register<GeneratedDirectory>("stage${name}ArcaneAssets") {
        description = "Stage the ${variant.name} Bazel Arcane OCI image assets."
        from(
            bundle.flatMap { config ->
                config.elements.map { elements ->
                    elements.single().asFile.resolve("app/assets")
                }
            },
        )
    }
    variant.sources.assets?.addGeneratedSourceDirectory(
        stageArcaneAssets,
        GeneratedDirectory::outputDirectory,
    )
    // ui-image.tar already holds a gzip-compressed OCI layer blob; skip APK re-compression.
    variant.androidResources.noCompress.add("assets/ui-image.tar")
    variant.androidResources.noCompress.addAll(
        variant.artifacts.get(SingleArtifact.ASSETS).map { merged ->
            val root = merged.asFile
            root.resolve("mnt").walkTopDown().filter { it.isFile }
                .map { "assets/" + it.relativeTo(root).invariantSeparatorsPath }.sorted().toList()
        },
    )

    val generate = tasks.register<GenerateSplashPortraits>("generate${name}SplashPortraits") {
        // 静帧原件归档在 docs/design, 移动或清理该目录会改变 App 的构建输入。
        portrait.set(repository.file("docs/design/mascot-splash-still.png"))
    }
    variant.sources.res?.addGeneratedSourceDirectory(
        generate,
        GenerateSplashPortraits::resourceDirectory,
    )
    variant.androidTest?.let { androidTest ->
        val stageTestAssets = tasks.register<GeneratedDirectory>("stage${name}AndroidTestAssets") {
            description = "Stage Bazel android_test assets (busybox-aarch64) for ${variant.name}."
            from(
                bazelNativeBundleDebug.flatMap { config ->
                    config.elements.map { elements ->
                        elements.single().asFile.resolve("app-androidTest/assets")
                    }
                },
            )
        }
        androidTest.sources.assets?.addGeneratedSourceDirectory(
            stageTestAssets,
            GeneratedDirectory::outputDirectory,
        )
    }
}
