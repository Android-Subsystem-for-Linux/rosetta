import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CargoExec

// Linux 客体的窗口库由 winsys 自己的 CMake 入口构建（需要 Bazel 与 Clang/libc++），
// 这里提供 Android 宿主渲染库（含树外 Android 窗口与合成桥接）与 Clippy 入口。
plugins {
    base
}

val repository = rootProject.layout.projectDirectory
val vcpkgRootDep = configurations.dependencyScope("vcpkgRootDep")
val vcpkgRootStamp = configurations.resolvable("vcpkgRootStamp") {
    extendsFrom(vcpkgRootDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
}
dependencies {
    vcpkgRootDep(project(":"))
}

val androidRendererDir = layout.buildDirectory.dir("android-arm64")
val androidRenderer = tasks.register<CMakeBuild>("androidRenderer") {
    group = "build"
    description = "Build the Android gfxstream host renderer with the out-of-tree window bridge."
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(androidRendererDir)
    android.set(true)
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    inputs.files(
        "CMakeLists.txt",
        "Cargo.toml",
        "src/lib.rs",
        "src/bionic26.rs",
        "native/android/renderer.cmake",
        "native/android/link.cmake.in",
        "native/android/ndk-module.in",
        "native/android/android_window_bridge.h",
        "native/android/android_window_bridge.cpp",
        repository.file("Cargo.toml"),
        repository.file("Cargo.lock"),
        repository.file("rust-toolchain.toml"),
    )
    inputs.files(
        repository.dir("3rdparty/gfxstream").asFileTree.matching { exclude(".git", "bazel-*") },
    ).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.property("minSdk", providers.gradleProperty("androidMinSdk"))
    inputs.property("cmakeVersion", providers.gradleProperty("cmakeVersion"))
    outputs.dir(androidRendererDir.map { it.dir("out") })
    outputs.file(androidRendererDir.map { it.file("libgfxstream_backend.so") })
}

configurations.consumable("androidRendererOutput") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-android-renderer"))
    outgoing.artifact(androidRendererDir.map { it.dir("out") }) {
        builtBy(androidRenderer)
    }
}

val guestGraphicsDir = providers.gradleProperty("rosetta.guestGraphicsDir")
    .map { layout.projectDirectory.dir(it) }
    .orElse(layout.buildDirectory.dir("guest-arm64/bundle"))

configurations.consumable("guestGraphicsOutput") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-guest-graphics"))
    outgoing.artifact(guestGraphicsDir)
}

// 窗口 crate 的构建脚本只在 Linux 目标上读取 gfxstream SDK；其他宿主按普通 crate 检查。
val clippy = if (providers.systemProperty("os.name").get() == "Linux") {
    tasks.register<CMakeBuild>("clippy") {
        description = "Check the Linux window libraries against their pinned gfxstream SDK."
        sourceDirectory.set(layout.projectDirectory)
        buildDirectory.set(layout.buildDirectory.dir("lint"))
        vcpkgStamp.from(vcpkgRootStamp)
        // CMake 要求 Clang 18 或更新；Ubuntu 24.04 的 clang 包即是 18。
        definitions.putAll(
            mapOf(
                "BUILD_TESTING" to "OFF",
                "CMAKE_C_COMPILER" to "clang",
                "CMAKE_CXX_COMPILER" to "clang++",
            ),
        )
        targets.add("winsys-clippy")
    }
} else {
    tasks.register<CargoExec>("clippy") {
        description = "Check the window crates on a non-Linux host."
        args(
            "clippy", "--package", "winsys", "--package", "winsys-platform",
            "--package", "winsys-window", "--locked", "--all-targets", "--", "-D", "warnings",
        )
    }
}
clippy.configure { group = "verification" }
tasks.named("check") { dependsOn(clippy) }
