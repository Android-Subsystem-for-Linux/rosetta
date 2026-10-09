plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.protobuf)
}

android {
    namespace = "com.github.rosetta.proto"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    defaultConfig { minSdk = providers.gradleProperty("androidMinSdk").get().toInt() }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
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
