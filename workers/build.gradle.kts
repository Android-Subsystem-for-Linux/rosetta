plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ksp) // @RosettaProcess 占位 service 生成(红线 10)
    alias(libs.plugins.protobuf) // JVM proto codegen(protoc 本地插件钉版)
}

/* manifest 注册块输出路径(处理器经此 arg 落盘):直写 AGP
 * manifests 贡献位(build/generated/manifest/ksp/,下方
 * addStaticManifestFile 同路径登记;零中间任务零拷贝)。 */
ksp {
    arg("manifest.out",
        layout.buildDirectory.file("generated/manifest/ksp/AndroidManifest.xml").get().asFile.absolutePath)
}

android {
    namespace = "com.github.rosetta.workers"
    compileSdk = 36

    defaultConfig {
        /* minSdk 26 = 真支持(rosetta_compat 补 API 28+ bionic 缺口) */
        minSdk = 26
    }

    sourceSets {
        /* proto 源面 = 仓顶 /proto(spawn.v1 + runsc.v1 两件;wire/
         * worker 等 Go 专属面不入 JVM codegen);生成件源集挂接 =
         * protobuf 插件自动面(proto = 插件注入源集的扩展,API 类型
         * 无静态 extensions 属性——经 ExtensionAware 显式取;
         * setIncludes = 置换(插件默认 **\/\*.proto 为并集语义)) */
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

/* manifest 合并 = AGP ManifestMerger2(variant.sources.manifests;
 * AGP 8.13 公开 API):KSP 池条目 = KSP 直写贡献位 +
 * addStaticManifestFile 同路径登记(用户定向:零拷贝零中间任务;
 * KSP arg 无 variant 面,debug/release 共享同一路径,变体各自 ksp
 * 重写后各自合并);debug 接入边 = src/debug overlay 完整 manifest
 * 文档级合并。时序 = 下面唯一显式序边(旧手写文本合成任务退役:
 * clean 后其输入裸奔实砰 + 强耦合 kotlin 任务名)。 */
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

/* spawn.v1 + runsc.v1 JVM codegen(proto 单一事实源;protobuf-gradle
 * 插件 + protoc 本地插件钉版——grpc-kotlin 官方接法):生成件 =
 * protobuf-java 消息 + grpc-java 存根底座 + grpc-kotlin 协程存根
 * (wire 编解码一律生成件,禁手写);源集挂接与任务依赖 = 插件自动面。
 * 钉版同源 = libs.versions.toml 直引(codegen 与 runtime 同一版本
 * 引用,漂移结构性不可能)。 */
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
            /* java builtin 显式声明(插件 Android 变体路径不默认
             * 注册,与 Java 工程路径不同——grpc-java 官方 android
             * 示例同款) */
            it.builtins {
                create("java")
            }
        }
    }
}

dependencies {
    /* gobind 类面(解包自 gomobile AAR;ConfigurableFileCollection.
     * builtBy 携带任务序——本模块 compileKotlin 与 app 端 dex/打包
     * 都自动先跑 native 构建 + 解包) */

    implementation(project(":core")) // gomobile 产物(native 链 + aar 载荷注入在彼侧,任务序 = AGP 图)
    implementation(project(":uds"))
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)
    ksp(project(":ksp"))                    // 处理器(子类 + manifest 生成)

    /* JVM 伴生 spawn 服务 + 接入边(runsc.v1):grpc-java 底座 +
     * grpc-kotlin 存根(协程形态)+ 自研 unix 域 socket 包
     * (services.uds,纯 JVM——junixsocket 与 Go 桥均已移除);
     * 运行时钉版在 libs.versions.toml(protobuf{} codegen 块同引) */
    implementation(libs.grpc.okhttp)
    implementation(libs.grpc.core)
    implementation(libs.grpc.api)
    implementation(libs.grpc.stub) // java 存根底座(@StubFor 编译依赖)
    implementation(libs.grpc.kotlin.stub) // 协程存根面
    /* 生成件运行时(ProtoUtils marshaller + 消息类) */
    implementation(libs.grpc.protobuf)
    implementation(libs.protobuf.java)
    implementation(libs.kotlinx.coroutines.core)
    /* Ktor IO(用户拍板 2026-09-12):JVM 侧字节面统一件(stdio 管道
     * 泵的 packet 组帧);阻塞调用一律 Dispatchers.IO 协程承载,
     * 禁裸线程。3.0.3 上限 = 项目 Kotlin 2.0.21 工具链可读元数据
     * (3.5.x 编于 Kotlin 2.3,元数据不兼容——工具链升级后回 3.5.x)。 */
    implementation(libs.ktor.io)
}
