package buildbridge

import org.gradle.api.Action

/** Settings DSL configuring the Bazel-backed Gradle IDE facade. */
open class BazelIdeExtension(private val onConfigured: Action<BazelIdeExtension>) {
    var versionsFile: String = "bazel/toolchains/android_versions.bzl"
    var appVersionFile: String = "app/version.bzl"
    var aspect: String = "//bazel/ide:project_info.bzl%ide_project_info_aspect"
    var appPackage: String = "app"
    var applicationId: String = ""
    var testInstrumentationRunner: String = "androidx.test.runner.AndroidJUnitRunner"
    var ideTargetScopes: List<String> = listOf("//...")
    var apkTargets: Map<String, String> = emptyMap()
    var bundleTargets: Map<String, String> = emptyMap()

    fun configure(action: Action<BazelIdeExtension>) {
        action.execute(this)
        onConfigured.execute(this)
    }
}
