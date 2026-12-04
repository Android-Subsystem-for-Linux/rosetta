import com.google.devtools.ksp.gradle.KspAATask

plugins {
    id("build.android.library")
    id("build.hilt")
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

/** Passes `manifest.out` as a relocatable `@OutputFile` so checkout paths stay out of cache keys. */
class ManifestOutArgProvider(
    @get:OutputFile
    val manifestOut: Provider<RegularFile>,
) : CommandLineArgumentProvider {
    override fun asArguments(): Iterable<String> =
        listOf("manifest.out=${manifestOut.get().asFile.absolutePath}")
}

android {
    namespace = "com.github.rosetta.worker"

    defaultConfig {
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        consumerProguardFiles("consumer-rules.pro")
    }
    buildFeatures { aidl = true }
}

/* AGP 按变体合并 KSP 生成的 Service 条目，避免多个 KSP 任务共用同一输出文件或泄露绝对路径。 */
androidComponents {
    onVariants { variant ->
        val cap = variant.name.replaceFirstChar { it.uppercaseChar() }
        val manifestRelPath = "generated/manifest/ksp/${variant.name}/AndroidManifest.xml"
        val manifestFile = layout.buildDirectory.file(manifestRelPath)
        variant.sources.manifests.addStaticManifestFile("build/$manifestRelPath")
        tasks.matching { it.name == "process${cap}Manifest" }.configureEach {
            dependsOn("ksp${cap}Kotlin")
        }
        tasks.withType(KspAATask::class.java)
            .matching { it.name == "ksp${cap}Kotlin" }
            .configureEach {
                commandLineArgumentProviders.add(ManifestOutArgProvider(manifestFile))
            }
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
