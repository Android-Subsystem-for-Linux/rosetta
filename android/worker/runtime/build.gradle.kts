plugins {
    id("build.android.library")
    id("build.hilt")
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

val generatedManifest = layout.buildDirectory.file("generated/manifest/ksp/AndroidManifest.xml")

ksp {
    arg("manifest.out", generatedManifest.get().asFile.absolutePath)
}

android {
    namespace = "com.github.rosetta.worker"

    defaultConfig {
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        consumerProguardFiles("consumer-rules.pro")
    }
    buildFeatures { aidl = true }
}

/* AGP 合并 KSP 生成的 Service 条目。 */
tasks.matching { it.name == "processDebugManifest" || it.name == "processReleaseManifest" }
    .configureEach {
        dependsOn(if (name.contains("Debug")) "kspDebugKotlin" else "kspReleaseKotlin")
    }

tasks.matching { it.name == "kspDebugKotlin" || it.name == "kspReleaseKotlin" }
    .configureEach {
        outputs.file(generatedManifest)
    }

androidComponents {
    onVariants { variant ->
        variant.sources.manifests.addStaticManifestFile(
            "build/generated/manifest/ksp/AndroidManifest.xml",
        )
    }
}

dependencies {
    implementation(project(":worker:annotations"))
    implementation(project(":startup:hilt"))
    implementation(libs.androidx.core)
    api(libs.androidx.lifecycle.runtime.ktx)
    api(libs.kotlinx.coroutines.core)
    api(libs.kotlinx.serialization.json)
    api(libs.androidx.room.runtime)
    implementation(libs.androidx.sqlite.framework)
    ksp(libs.androidx.room.compiler)
    ksp(project(":worker:ksp"))
    ksp(project(":startup:ksp"))

    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
}
