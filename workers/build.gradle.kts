plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ksp) // 为每个 worker 生成独立 Service
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

/* KSP 直接写出 Service manifest 贡献文件。 */
ksp {
    arg("manifest.out",
        layout.buildDirectory.file("generated/manifest/ksp/AndroidManifest.xml").get().asFile.absolutePath)
}

android {
    namespace = "com.github.rosetta.workers"
    compileSdk = 36

    defaultConfig {
        /* 原生构建和运行均从 API 26 起支持。 */
        minSdk = 26
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { aidl = true }
}

/* AGP 合并 KSP 生成的 Service 条目；debug 另加入接入边服务。 */
androidComponents {
    onVariants { variant ->
        variant.sources.manifests.addStaticManifestFile("build/generated/manifest/ksp/AndroidManifest.xml")
        if (variant.buildType == "debug") {
            variant.sources.manifests.addStaticManifestFile("src/debug/AndroidManifest.xml")
        }
    }
}
tasks.matching { it.name == "processDebugManifest" || it.name == "processReleaseManifest" }
    .configureEach {
        dependsOn(if (name.contains("Debug")) "kspDebugKotlin" else "kspReleaseKotlin")
    }

dependencies {
    /* core 提供 gomobile 生成的 Java 类和唯一 libgojni.so。 */

    implementation(project(":core"))
    implementation(project(":a64shim")) // executor 角色的 rust cdylib 与 uniffi 绑定
    implementation(project(":proto")) // JVM 专用消息与协程存根
    implementation(project(":uds"))
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)
    ksp(project(":ksp"))                    // 处理器(子类 + manifest 生成)

    /* JVM 伴生 spawn 服务和 runsc 接入边使用 gRPC/UDS。 */
    implementation(libs.grpc.okhttp)
    implementation(libs.grpc.core)
    implementation(libs.grpc.api)
    implementation(libs.grpc.stub) // java 存根底座(@StubFor 编译依赖)
    implementation(libs.grpc.kotlin.stub) // 协程存根面
    /* 生成件运行时(ProtoUtils marshaller + 消息类) */
    implementation(libs.grpc.protobuf)
    implementation(libs.protobuf.java)
    implementation(libs.kotlinx.coroutines.core)
    /* Ktor IO 组装 stdio 数据帧。 */
    implementation(libs.ktor.io)
}
