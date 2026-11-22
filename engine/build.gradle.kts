plugins {
    alias(libs.plugins.android.library)
    alias(libs.plugins.ksp)
}

android {
    namespace = "com.github.rosetta.engine"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    ndkVersion = providers.gradleProperty("ndkVersion").get()

    defaultConfig {
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    /* gobind 提供 engine Go 包的 gomobile 类；workers 提供 SupervisorPlugin 与公开 AIDL。 */
    implementation(project(":gobind"))
    implementation(project(":workers"))
    implementation(project(":proto"))
    implementation(libs.kotlinx.coroutines.core)
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

val goBin = rootProject.extra["goBin"] as String
val goSources = fileTree(layout.projectDirectory) {
    include("**/*.go")
    exclude("build/**")
}
tasks.register<Exec>("goFormat") {
    group = "formatting"
    description = "Format the Go sources of the engine."
    executable(File(File(goBin).parentFile, "gofmt"))
    argumentProviders.add { listOf("-w") + goSources.files.map { it.absolutePath }.sorted() }
}
val androidClang = androidComponents.sdkComponents.ndkDirectory.map { ndk ->
    ndk.asFileTree.matching {
        include("toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang")
    }
        .singleFile
}
// engine 只在 Android 上构建，lint 使用 core 固定版本的 golangci-lint。
tasks.register<Exec>("goLint") {
    group = "verification"
    description = "Run golangci-lint on the engine for Android arm64."
    dependsOn(":core:buildGoTools", ":core:generateGoSources")
    workingDir(layout.projectDirectory)
    environment("GOOS", "android")
    environment("GOARCH", "arm64")
    environment("CGO_ENABLED", "1")
    environment("GOFLAGS", "-buildvcs=false")
    environment("PATH", rootProject.extra["toolPath"] as String)
    doFirst { environment("CC", androidClang.get().absolutePath) }
    commandLine(
        project(":core").layout.buildDirectory.file("go-tools/golangci-lint").get().asFile,
        "run",
        "--config",
        rootProject.file(".golangci.yml"),
        "./...",
    )
}
