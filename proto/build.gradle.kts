plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.protobuf)
}

// Buf 的模块根目录也是本项目目录；Gradle 生成件放到源码树外。
layout.buildDirectory = rootProject.layout.buildDirectory.dir("proto")

android {
    namespace = "com.github.rosetta.proto"
    compileSdk = 36
    defaultConfig { minSdk = 26 }
    sourceSets {
        named("main") {
            (this as ExtensionAware).extensions.configure<SourceDirectorySet>("proto") {
                srcDir("rosetta/spawn/v1")
                srcDir("rosetta/runsc/v1")
                srcDir("../workers/src/main/proto/rosetta/spawn/v1")
                setIncludes(listOf("*.proto"))
            }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

protobuf {
    protoc { artifact = "com.google.protobuf:protoc:${libs.versions.protobufJava.get()}" }
    plugins {
        create("grpc") { artifact = "io.grpc:protoc-gen-grpc-java:${libs.versions.grpc.get()}" }
        create("grpckt") { artifact = "io.grpc:protoc-gen-grpc-kotlin:${libs.versions.grpcKotlin.get()}:jdk8@jar" }
    }
    generateProtoTasks {
        all().forEach {
            it.plugins {
                create("grpc")
                create("grpckt")
            }
            it.builtins { create("java") }
        }
    }
}

dependencies {
    api(libs.grpc.api)
    api(libs.grpc.stub)
    api(libs.grpc.kotlin.stub)
    api(libs.grpc.protobuf)
    api(libs.protobuf.java)
    api(libs.kotlinx.coroutines.core)
}
