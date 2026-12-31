pluginManagement {
    includeBuild("tools/gradle-bridge")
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
    id("build.bazel.ide")
}

bazelIde.configure {
    versionsFile = "bazel/toolchains/android_versions.bzl"
    appVersionFile = "app/version.bzl"
    aspect = "//bazel/ide:project_info.bzl%ide_project_info_aspect"
    appPackage = "app/base"
    applicationId = "com.github.asl.rosetta"
    testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    ideTargetScopes = listOf("//...")
    apkTargets = mapOf(
        "debug" to "//app:rosetta_debug",
        "release" to "//app:rosetta_release",
        "debugAndroidTest" to "//app:rosetta_android_test",
    )
    bundleTargets = mapOf(
        "debug" to "//app:rosetta_debug_aab",
        "release" to "//app:rosetta_release_aab",
    )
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
    }
}

rootProject.name = "rosetta"
