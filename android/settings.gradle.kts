pluginManagement {
    // 约定插件、远端缓存适配器与 Bazel 产物桥接任务。
    includeBuild("build-logic")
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

plugins {
    id("build.remote.cache")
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
        exclusiveContent {
            forRepository {
                ivy("https://github.com/bazelbuild/bazel/releases/download") {
                    name = "bazelReleases"
                    patternLayout {
                        artifact("[revision]/[artifact]-[revision]-[classifier](.[ext])")
                    }
                    metadataSources { artifact() }
                }
            }
            filter {
                includeModule("com.github.bazelbuild", "bazel")
            }
        }
    }
}

rootProject.name = "rosetta"
include(":app")
include(":baselineprofile")
include(":worker:annotations")
include(":worker:ksp")
include(":worker:runtime")
include(":startup:annotations")
include(":startup:core")
include(":startup:hilt")
include(":startup:ksp")
include(":sys:core")
include(":sys:audio")
include(":sys:display")
include(":proto")
include(":uds")
include(":devtools")
