plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ksp)
    alias(libs.plugins.android.legacy.kapt)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // Report upgrade suggestions without treating dependency age as a code defect.
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    namespace = "com.github.rosetta.workers"
    compileSdk = 36

    defaultConfig {
        /* 原生构建和运行均从 API 26 起支持。 */
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { aidl = true }
    // This KSP contribution is merged as the manifest, not packaged as a Java resource.
    packaging.resources.excludes += "worker-services.xml"
}

/* AGP 合并 KSP 生成的 Service 条目。 */
androidComponents {
    onVariants { variant ->
        val capitalized = variant.name.replaceFirstChar { it.uppercaseChar() }
        val servicesDirectory = "build/generated/role-services/${variant.name}"
        val stageServices = tasks.register<Sync>("stage${capitalized}RoleServices") {
            dependsOn("kapt${capitalized}Kotlin")
            from(
                layout.buildDirectory.dir(
                    "intermediates/built_in_kapt_classes_dir/${variant.name}/kapt${capitalized}Kotlin",
                ),
            ) { include("META-INF/services/**") }
            into(servicesDirectory)
        }
        variant.sources.resources?.addStaticSourceDirectory(servicesDirectory)
        tasks.withType<Sync>().matching { it.name == "process${capitalized}JavaRes" }
            .configureEach {
                dependsOn(stageServices)
                exclude("worker-services.xml")
            }
        variant.sources.manifests.addStaticManifestFile(
            "build/generated/ksp/${variant.name}/resources/worker-services.xml",
        )
    }
}
tasks.matching { it.name == "processDebugManifest" || it.name == "processReleaseManifest" }
    .configureEach {
        dependsOn(if (name.contains("Debug")) "kspDebugKotlin" else "kspReleaseKotlin")
    }

/* KSP 增量状态在构建失败后可能丢失输出目录仍自认最新——本处理器输出
 * 便宜(单文件+512 子类),一律强制重跑,杜绝陈旧状态。 */
tasks.matching { it.name == "kspDebugKotlin" || it.name == "kspReleaseKotlin" }
    .configureEach { outputs.upToDateWhen { false } }

dependencies {
    /* core 提供 gomobile 生成的 Java 类和唯一 libgojni.so。 */
    implementation(project(":core"))
    implementation(project(":a64shim")) // executor 角色的 rust cdylib 与 uniffi 绑定
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)
    ksp(project(":ksp")) // 处理器(子类 + manifest 生成)

    // UniFFI uses JNA only when an executor initializes its native binding.
    implementation(variantOf(libs.jna) { artifactType("aar") })
    implementation(libs.kotlinx.coroutines.core)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.androidx.room.runtime)
    implementation(libs.androidx.sqlite.framework)
    ksp(libs.androidx.room.compiler)
    compileOnly(libs.auto.service.annotations)
    kapt(libs.auto.service)
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}
