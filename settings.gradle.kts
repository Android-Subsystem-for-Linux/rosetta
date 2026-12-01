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
        // Cosmopolitan 预编译 APE 交叉工具链，版本与 SHA-256 固定在 rose/build.gradle.kts。
        ivy("https://github.com/jart/cosmopolitan/releases/download/") {
            name = "cosmopolitanReleases"
            patternLayout { artifact("[revision]/[artifact]-[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("cosmopolitan") }
        }
        // vcpkg 端口注册表归档与预编译宿主二进制，版本与校验和固定在根 build.gradle.kts。
        ivy("https://github.com/microsoft/vcpkg/archive/") {
            name = "vcpkgArchive"
            patternLayout { artifact("[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("vcpkg") }
        }
        ivy("https://github.com/microsoft/vcpkg-tool/releases/download/") {
            name = "vcpkgToolReleases"
            patternLayout { artifact("[revision]/[artifact]") }
            metadataSources { artifact() }
            content { includeGroup("vcpkg-tool") }
        }
    }
}

rootProject.name = "rosetta"
include(":app")
include(":core")
include(":proto")
include(":ksp")
include(":annotations")
include(":shim")
include(":sysroot")
include(":xta64")
include(":winsys")
include(":uds")
include(":rose")
