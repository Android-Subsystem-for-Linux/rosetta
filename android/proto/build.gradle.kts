import org.gradle.api.file.SourceDirectorySet
import org.gradle.api.plugins.ExtensionAware

plugins {
    id("rosetta.android.library")
    alias(libs.plugins.protobuf)
}

android {
    namespace = "com.github.rosetta.proto"
    sourceSets.named("main") {
        (this as ExtensionAware).extensions.configure<SourceDirectorySet>("proto") {
            srcDir("../../contracts/proto")
        }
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
        // Keep package paths directly under the source root registered by the plugin.
        // https://github.com/google/protobuf-gradle-plugin/issues/814
        all().forEach { task ->
            task.plugins {
                create("grpc") { outputSubDir = "." }
                create("grpckt") { outputSubDir = "." }
            }
            task.builtins { create("java") { outputSubDir = "." } }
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
