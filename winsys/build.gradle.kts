import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CargoExec

// Linux 客体的窗口库由 winsys 自己的 CMake 入口构建（需要 Bazel、Clang/libc++ 与 X11 头文件），
// 这里只提供 Android 宿主渲染库与 Clippy 两个入口。
plugins {
    base
}

val vcpkgRootDep = configurations.dependencyScope("vcpkgRootDep")
val vcpkgRootStamp = configurations.resolvable("vcpkgRootStamp") {
    extendsFrom(vcpkgRootDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
}
dependencies {
    vcpkgRootDep(project(":"))
}

tasks.register<CMakeBuild>("androidRenderer") {
    group = "build"
    description = "Build the optional Android gfxstream host for winsys."
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(layout.buildDirectory.dir("android-arm64"))
    android.set(true)
    definitions.put("CMAKE_BUILD_TYPE", "Release")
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
