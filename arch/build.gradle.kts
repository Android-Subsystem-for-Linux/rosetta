plugins {
    id("rosetta.android.library")
    alias(libs.plugins.ksp)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

ksp {
    arg(
        "manifest.out",
        layout.buildDirectory.file("generated/manifest/ksp/AndroidManifest.xml")
            .get().asFile.absolutePath,
    )
}

android {
    namespace = "com.github.rosetta.arch"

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

/* KSP 增量状态在构建失败后可能丢失输出目录仍自认最新——本处理器输出
 * 便宜(单文件+512 子类),一律强制重跑,杜绝陈旧状态。 */
tasks.matching { it.name == "kspDebugKotlin" || it.name == "kspReleaseKotlin" }
    .configureEach { outputs.upToDateWhen { false } }

androidComponents {
    onVariants { variant ->
        variant.sources.manifests.addStaticManifestFile(
            "build/generated/manifest/ksp/AndroidManifest.xml",
        )
    }
}

dependencies {
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)
    implementation(libs.androidx.core)
    api(libs.androidx.lifecycle.runtime.ktx)
    api(libs.kotlinx.coroutines.core)
    api(libs.kotlinx.serialization.json)
    api(libs.androidx.room.runtime)
    implementation(libs.androidx.sqlite.framework)
    ksp(libs.androidx.room.compiler)
    ksp(project(":ksp")) // 处理器(子类 + manifest 生成)

    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
}
