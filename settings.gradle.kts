pluginManagement {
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
        // xta64 的 arm64 glibc 闭包取自 Debian 快照归档，版本与 SHA-256 固定在 core/build.gradle.kts。
        ivy("https://snapshot.debian.org/archive/debian/20260929T000000Z/pool/main/") {
            name = "debianSnapshot"
            patternLayout { artifact("g/[module]/[artifact]_[revision]_arm64.[ext]") }
            metadataSources { artifact() }
            content { includeGroup("debian") }
        }
    }
}

rootProject.name = "rosetta"
include(":app")
include(":core")
include(":proto")
include(":workers")
include(":ksp")
include(":annotations")
include(":shim")
include(":lint-rules")
project(":lint-rules").projectDir = file("ci/lint-rules")
