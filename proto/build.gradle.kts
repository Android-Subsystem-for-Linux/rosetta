plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.protobuf)
}

// Keep generated files outside Buf's module source directory.
layout.buildDirectory = rootProject.layout.buildDirectory.dir("proto")

android {
    namespace = "com.github.rosetta.proto"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    defaultConfig { minSdk = providers.gradleProperty("androidMinSdk").get().toInt() }
    lint {
        abortOnError = true
        warningsAsErrors = true
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    sourceSets {
        named("main") {
            (this as ExtensionAware).extensions.configure<SourceDirectorySet>("proto") {
                setSrcDirs(listOf("."))
                include("rosetta/**/*.proto")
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
        create("grpckt") {
            artifact = "io.grpc:protoc-gen-grpc-kotlin:${libs.versions.grpcKotlin.get()}:jdk8@jar"
        }
    }
    generateProtoTasks {
        all().forEach { task ->
            task.plugins {
                create("grpc")
                create("grpckt")
            }
            task.builtins { create("java") }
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
