plugins {
    `kotlin-dsl`
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

dependencies {
    // 复用主版本目录的 gRPC / Protobuf，供内置 build.remote.cache Settings 插件直连 REAPI v2。
    implementation(libs.grpc.api)
    implementation(libs.grpc.okhttp)
    implementation(libs.grpc.stub)
    implementation(libs.protobuf.java)

    testImplementation(libs.junit)
}

gradlePlugin {
    plugins {
        register("remoteCache") {
            id = "build.remote.cache"
            implementationClass = "buildlogic.cache.RemoteCachePlugin"
        }
    }
}
