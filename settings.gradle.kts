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
    aspect = "//bazel/ide:project_info.bzl%ide_project_info_aspect"
    appPackage = "app/base"
    applicationId = "com.github.asl.rosetta"
    testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    ideTargets = listOf(
        "//app/base:app_impl",
        "//app/base:app_hilt_components",
        "//app/base:app_unit_tests_lib",
        "//app/base:app_android_test_lib",
        "//app/devtools:devtools",
        "//app/display:display",
        "//app/benchmark:benchmark_lib",
        "//framework/binder/discovery:unit_tests_lib",
        "//framework/binder/discovery:android_test_lib",
        "//framework/binder/ksp:ksp",
        "//framework/binder/runtime:unit_tests_lib",
        "//framework/foundation/kotlin:unit_tests_lib",
        "//framework/foundation/kotlin:android_test_lib",
        "//framework/gobind/kotlin:unit_tests_lib",
        "//framework/grpcjsb/kotlin:unit_tests_lib",
        "//framework/hilt:unit_tests_lib",
        "//framework/startup/ksp:ksp",
        "//framework/startup/ksp:startup_task_processor_test",
        "//framework/process/ksp:ksp",
        "//framework/process/ksp:process_manifest_test_lib",
        "//framework/process/runtime:unit_tests_lib",
        "//framework/startup/core:unit_tests_lib",
        "//runtime/audio/kotlin:unit_tests_lib",
        "//runtime/bluetooth/kotlin:unit_tests_lib",
        "//runtime/camera/kotlin:unit_tests_lib",
        "//runtime/codec/kotlin:unit_tests_lib",
        "//runtime/core/kotlin:unit_tests_lib",
        "//runtime/display/kotlin/server:unit_tests_lib",
        "//runtime/display/kotlin/server:android_test_lib",
        "//runtime/display/kotlin/client:unit_tests_lib",
        "//runtime/engine/kotlin:unit_tests_lib",
        "//runtime/tpm/kotlin:unit_tests_lib",
        "//tools/gobind/kotlin:gobind_codegen",
        "//tools/gobind/kotlin:codegen_test_lib",
        "//tests/gobind/kotlin:tests_lib",
        "//tests/hilt:e2e_test_lib",
        "//tests/split-smoke:smoke_feature_lib",
    )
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
