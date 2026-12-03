import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GeneratedDirectory
import com.github.rosetta.gradle.ModuleRuntimeAssets

plugins {
    id("rosetta.android.library")
    id("rosetta.toolchain")
    alias(libs.plugins.ksp)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath，parcelize 插件按裸 id 应用（不带版本）。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

android {
    namespace = "com.github.rosetta.displaysys"
    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    buildFeatures { aidl = true }
}

val winsysRendererDep = configurations.dependencyScope("winsysRendererDep")
val winsysRendererOut = configurations.resolvable("winsysRendererOut") {
    extendsFrom(winsysRendererDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-android-renderer"))
}

val winsysGuestDep = configurations.dependencyScope("winsysGuestDep")
val winsysGuestOut = configurations.resolvable("winsysGuestOut") {
    extendsFrom(winsysGuestDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-guest-graphics"))
}

dependencies {
    implementation(project(":arch"))
    implementation(libs.androidx.annotation)
    implementation(variantOf(libs.jna) { artifactType("aar") })
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
    winsysRendererDep(project(":winsys"))
    winsysGuestDep(project(":winsys"))
    testImplementation(libs.junit)
    androidTestImplementation(project(":proto"))
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
}

val repository = rootProject.layout.projectDirectory
val nativeDir = layout.buildDirectory.dir("android-arm64")
val rendererDirProvider = winsysRendererOut.flatMap { config ->
    config.elements.map { elements -> elements.single().asFile.absolutePath }
}

val buildDisplay = tasks.register<CMakeBuild>("buildDisplay") {
    group = "build"
    description = "Build the Android display server (Kumquat, control, VSYNC, input) for arm64."
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(nativeDir)
    android.set(true)
    rust.set(true)
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    definitions.put("WINSYS_RENDERER_DIR", rendererDirProvider)
    targets.add("display_jni")
    inputs.files(winsysRendererOut)
    inputs.files(
        "Cargo.toml",
        "build.rs",
        "CMakeLists.txt",
        "audit-symbols.cmake.in",
        "uniffi.toml",
    )
    inputs.files(fileTree("src") { include("**/*.rs") })
    inputs.files(repository.file("proto/src/main/proto/rosetta/display/display.proto"))
    inputs.files(repository.file("Cargo.toml"), repository.file("Cargo.lock"))
    inputs.files(repository.file("rust-toolchain.toml"), repository.file(".cargo/config.toml"))
    inputs.files(repository.dir("3rdparty/corrosion").asFileTree.matching { exclude(".git") })
        .withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.property("minSdk", providers.gradleProperty("androidMinSdk"))
    inputs.property("cmakeVersion", providers.gradleProperty("cmakeVersion"))
    outputs.dir(nativeDir.map { it.dir("jni") })
    outputs.dir(nativeDir.map { it.dir("uniffi") })
}

// Stage guest graphics assets and their execute-bit manifest via ModuleRuntimeAssets.
android.sourceSets.getByName("main").assets.setSrcDirs(emptyList<File>())

val stageDisplayAssets = tasks.register<ModuleRuntimeAssets>("stageDisplayAssets") {
    group = "build"
    description = "Stage guest display/graphics assets and generate mnt/manifests/graphics.json."
    dependsOn(winsysGuestOut)
    sourceAssets.set(layout.projectDirectory.dir("src/main/assets"))
    bundleDirectory.set(
        layout.dir(
            winsysGuestOut.flatMap { config ->
                config.elements.map { elements -> elements.single().asFile }
            },
        ),
    )
    bundleSubdir.set("graphics")
    manifestName.set("graphics")
    outputDirectory.set(layout.buildDirectory.dir("generated/displayRuntimeAssets"))
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    variant.sources.assets?.addGeneratedSourceDirectory(
        stageDisplayAssets,
        ModuleRuntimeAssets::outputDirectory,
    )
    val native = tasks.register<GeneratedDirectory>("stage${name}Display") {
        dependsOn(buildDisplay)
        from(nativeDir.map { it.dir("jni") })
    }
    variant.sources.jniLibs?.addGeneratedSourceDirectory(
        native,
        GeneratedDirectory::outputDirectory,
    )
    val bindings = tasks.register<GeneratedDirectory>("stage${name}UniFFIBindings") {
        description = "Stage ${variant.name} UniFFI Kotlin bindings."
        dependsOn(buildDisplay)
        from(nativeDir.map { it.dir("uniffi") })
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        bindings,
        GeneratedDirectory::outputDirectory,
    )
    val notices = tasks.register<GeneratedDirectory>("stage${name}DisplayNotices") {
        dependsOn(buildDisplay)
        inputs.files(winsysRendererOut)
        into("licenses/display") {
            from(repository.file("LICENSE")) { rename { "Rosetta-GPL-3.0.txt" } }
            from(
                winsysRendererOut.flatMap { config ->
                    config.elements.map {
                        it.single().asFile.resolve("share/licenses/gfxstream/LICENSE")
                    }
                },
            ) {
                rename { "gfxstream-LICENSE.txt" }
            }
        }
    }
    variant.sources.assets?.addGeneratedSourceDirectory(
        notices,
        GeneratedDirectory::outputDirectory,
    )
}

val clippy = tasks.register<CargoExec>("clippy") {
    group = "verification"
    description = "Check the Android display server against libgfxstream_backend.so."
    dependsOn(winsysRendererOut)
    android.set(true)
    args(
        "clippy", "--locked", "--target", "aarch64-linux-android",
        "--package", "rosetta-display",
        "--features", "android-display", "--all-targets",
        "--", "-D", "warnings",
    )
    doFirst {
        val libDir = winsysRendererOut.get().singleFile.resolve("lib").absolutePath
        environment("ROSETTA_GFXSTREAM_LIB_DIR", libDir)
    }
}

val hostTest = tasks.register<CargoExec>("hostTest") {
    group = "verification"
    description = "Run host unit tests for rosetta-display protocol and pixel helpers."
    args("test", "--locked", "--package", "rosetta-display")
}

tasks.named("check") { dependsOn(clippy, hostTest) }
