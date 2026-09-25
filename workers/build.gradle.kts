plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ksp) // 为每个 worker 生成独立 Service
    alias(libs.plugins.protobuf) // JVM protobuf 与 gRPC 生成件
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

    sourceSets {
        /* JVM 仅生成 spawn 与 runsc 消息；worker 控制协议由 Go 使用。 */
        named("main") {
            (this as ExtensionAware).extensions
                .configure<SourceDirectorySet>("proto") {
                    srcDir("../proto")
                    setIncludes(listOf("rosetta/spawn/v1/**", "rosetta/runsc/v1/**"))
                }
        }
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

/* protoc、gRPC Java 和 gRPC Kotlin 的版本来自统一版本目录。 */
protobuf {
    protoc {
        artifact = "com.google.protobuf:protoc:${libs.versions.protobufJava.get()}"
    }
    plugins {
        create("grpc") {
            artifact = "io.grpc:protoc-gen-grpc-java:${libs.versions.grpc.get()}"
        }
        create("grpckt") {
            artifact = "io.grpc:protoc-gen-grpc-kotlin:${libs.versions.grpcKotlin.get()}:jdk8@jar"
        }
    }
    generateProtoTasks {
        all().forEach {
            it.plugins {
                create("grpc")
                create("grpckt")
            }
            /* Android 变体显式生成 Java 消息类。 */
            it.builtins {
                create("java")
            }
        }
    }
}

dependencies {
    /* core 提供 gomobile 生成的 Java 类和唯一 libgojni.so。 */

    implementation(project(":core"))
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
