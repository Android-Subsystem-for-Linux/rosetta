pluginManagement {
    // 约定插件与任务类型：每类构建（Go、Cargo、CMake、pnpm、资源打包）只有一份实现。
    includeBuild("toolchains")
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        maven("https://maven.mozilla.org/maven2/") {
            name = "mozilla"
            content { includeGroup("org.mozilla.geckoview") }
        }
        // winsys 客体 ARM64 交叉编译 sysroot 与官方预编译 libc++ 18 运行库（glibc 2.37、wlroots 0.17.1 ABI），
        // 版本与 SHA-256 固定在 winsys/build.gradle.kts。
        ivy("https://snapshot.debian.org/archive/debian/20240415T000000Z/pool/main/") {
            name = "debianWinsysSnapshot"
            patternLayout { artifact("[classifier]/[module]/[artifact]_[revision]_arm64.[ext]") }
            metadataSources { artifact() }
            content { includeGroup("debian-winsys") }
        }
        // vcpkg 端口注册表归档，commit 与 SHA-256 固定在根 build.gradle.kts；vcpkg-tool 由归档自带的官方 bootstrap 脚本校验安装。
        ivy("https://github.com/microsoft/vcpkg/archive/") {
            name = "vcpkgArchive"
            patternLayout { artifact("[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("vcpkg") }
        }
    }
}

rootProject.name = "rosetta"
include(":app")
include(":audiosys")
include(":displaysys")
include(":core")
include(":arch")
include(":proto")
include(":ksp")
include(":annotations")
include(":shim")
include(":xta64")
include(":winsys")
include(":uds")
include(":devtools")
