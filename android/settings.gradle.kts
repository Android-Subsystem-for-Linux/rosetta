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
include(":audiosys")
include(":displaysys")
include(":core")
include(":arch")
include(":proto")
include(":ksp")
include(":annotations")
include(":uds")
include(":devtools")
