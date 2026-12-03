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
        // 公共 AArch64 glibc 闭包取自 Debian 快照归档，版本与 SHA-256 固定在 sysroot/build.gradle.kts。
        ivy("https://snapshot.debian.org/archive/debian/20260929T000000Z/pool/main/") {
            name = "debianSnapshot"
            patternLayout { artifact("g/[module]/[artifact]_[revision]_arm64.[ext]") }
            metadataSources { artifact() }
            content { includeGroup("debian") }
        }
        // winsys 客体 ARM64 交叉编译 sysroot 与官方预编译 libc++ 18 运行库（glibc 2.37、wlroots 0.17.1 ABI），
        // 版本与 SHA-256 固定在 winsys/build.gradle.kts。
        ivy("https://snapshot.debian.org/archive/debian/20240415T000000Z/pool/main/") {
            name = "debianWinsysSnapshot"
            patternLayout { artifact("[classifier]/[module]/[artifact]_[revision]_arm64.[ext]") }
            metadataSources { artifact() }
            content { includeGroup("debian-winsys") }
        }
        // Cosmopolitan 预编译 APE 交叉工具链，版本与 SHA-256 固定在 devtools/build.gradle.kts。
        ivy("https://github.com/jart/cosmopolitan/releases/download/") {
            name = "cosmopolitanReleases"
            patternLayout { artifact("[revision]/[artifact]-[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("cosmopolitan") }
        }
        // vcpkg 端口注册表归档，commit 与 SHA-256 固定在根 build.gradle.kts；vcpkg-tool 由归档自带的官方 bootstrap 脚本校验安装。
        ivy("https://github.com/microsoft/vcpkg/archive/") {
            name = "vcpkgArchive"
            patternLayout { artifact("[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("vcpkg") }
        }
        // tini 静态 aarch64 二进制，版本与 SHA-256 固定在 core/build.gradle.kts。
        ivy("https://github.com/krallin/tini/releases/download/") {
            name = "tiniReleases"
            patternLayout { artifact("v[revision]/[artifact]") }
            metadataSources { artifact() }
            content { includeGroup("tini") }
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
include(":sysroot")
include(":xta64")
include(":winsys")
include(":uds")
include(":devtools")
