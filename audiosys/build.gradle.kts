import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GeneratedDirectory

plugins {
    id("rosetta.android.library")
    id("rosetta.toolchain")
    alias(libs.plugins.ksp)
}

android {
    namespace = "com.github.rosetta.audiosys"
    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
    }
}

val vcpkgRootDep = configurations.dependencyScope("vcpkgRootDep")
val vcpkgRootStamp = configurations.resolvable("vcpkgRootStamp") {
    extendsFrom(vcpkgRootDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
}

dependencies {
    implementation(project(":arch"))
    implementation(libs.androidx.annotation)
    implementation(variantOf(libs.jna) { artifactType("aar") })
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
    vcpkgRootDep(project(":"))
}

val repository = rootProject.layout.projectDirectory
val triplet = "arm64-android-api26"
val nativeDir = layout.buildDirectory.dir("android-arm64")
val buildAudio = tasks.register<CMakeBuild>("buildAudio") {
    group = "build"
    description = "Build the embedded PulseAudio core and Rust Oboe output for Android arm64."
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(nativeDir)
    android.set(true)
    vcpkgStamp.from(vcpkgRootStamp)
    vcpkgTriplet.set(triplet)
    vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    definitions.put("PULSE_ANDROID_API", providers.gradleProperty("androidMinSdk"))
    targets.add("audio_jni")
    inputs.files("Cargo.toml", "build.rs", "CMakeLists.txt", "uniffi.toml", "vcpkg.json")
    inputs.files(fileTree("src") { include("**/*.rs") })
    inputs.dir("pulse")
    inputs.files(repository.file("Cargo.toml"), repository.file("Cargo.lock"))
    inputs.files(repository.file("rust-toolchain.toml"), repository.file(".cargo/config.toml"))
    for (dependency in listOf("pulseaudio", "corrosion")) {
        inputs.files(repository.dir("3rdparty/$dependency").asFileTree.matching { exclude(".git") })
            .withPathSensitivity(PathSensitivity.RELATIVE)
    }
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.property("minSdk", providers.gradleProperty("androidMinSdk"))
    inputs.property("cmakeVersion", providers.gradleProperty("cmakeVersion"))
    outputs.dir(nativeDir.map { it.dir("jni") })
    outputs.dir(nativeDir.map { it.dir("uniffi") })
    outputs.file(nativeDir.map { it.file("pulse/meson/config.h") })
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val native = tasks.register<GeneratedDirectory>("stage${name}Audio") {
        dependsOn(buildAudio)
        from(nativeDir.map { it.dir("jni") })
    }
    variant.sources.jniLibs?.addGeneratedSourceDirectory(
        native,
        GeneratedDirectory::outputDirectory,
    )
    val bindings = tasks.register<GeneratedDirectory>("stage${name}UniFFIBindings") {
        description = "Stage ${variant.name} UniFFI Kotlin bindings."
        dependsOn(buildAudio)
        from(nativeDir.map { it.dir("uniffi") })
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        bindings,
        GeneratedDirectory::outputDirectory,
    )
    val notices = tasks.register<GeneratedDirectory>("stage${name}AudioNotices") {
        dependsOn(buildAudio)
        into("licenses/audio") {
            from(repository.file("LICENSE")) { rename { "Rosetta-GPL-3.0.txt" } }
            val pulse = repository.dir("3rdparty/pulseaudio")
            from(pulse.file("LICENSE")) { rename { "PulseAudio-LICENSE.txt" } }
            from(pulse.file("LGPL")) { rename { "PulseAudio-LGPL.txt" } }
            from(pulse.file("src/pulsecore/filter/LICENSE.WEBKIT")) {
                rename { "PulseAudio-WebKit.txt" }
            }
        }
        for (port in listOf("gettext-libintl", "libiconv", "libltdl", "libsndfile", "speexdsp")) {
            val notice = nativeDir.map {
                it.file("vcpkg_installed/$triplet/share/$port/copyright")
            }
            inputs.file(notice).withPropertyName("copyright_${port.replace('-', '_')}")
            from(notice) {
                into("licenses/audio")
                rename { "$port-copyright.txt" }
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
    description = "Check the Android audio server against its compiled PulseAudio ABI."
    dependsOn(buildAudio)
    android.set(true)
    args(
        "clippy", "--locked", "--target", "aarch64-linux-android",
        "--package", "rosetta-audio", "--package", "rosetta-pulse-bionic",
        "--features", "pulse-server", "--all-targets",
        "--", "-D", "warnings",
    )
    doFirst {
        val build = nativeDir.get().asFile
        environment("PULSE_SOURCE", repository.dir("3rdparty/pulseaudio").asFile)
        environment("PULSE_BUILD", build.resolve("pulse/meson"))
        environment("PULSE_DEPENDENCIES", build.resolve("vcpkg_installed/$triplet"))
        environment("PULSE_NDK_TOOLCHAIN", toolchain.get().ndkBin.parentFile)
        environment("PULSE_ANDROID_API", providers.gradleProperty("androidMinSdk").get())
    }
}

tasks.named("check") { dependsOn(clippy) }
