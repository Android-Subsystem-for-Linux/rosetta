package buildlogic.conventions

import com.android.build.api.dsl.CommonExtension
import org.gradle.api.JavaVersion
import org.gradle.api.Project
import org.gradle.kotlin.dsl.withType
import org.jetbrains.kotlin.gradle.tasks.KotlinCompilationTask

/** Settings every module of one kind shares; the SDK levels come from gradle.properties. */
internal object Conventions {
    fun android(project: Project, android: CommonExtension) {
        val properties = project.providers
        android.compileSdk = properties.gradleProperty("androidCompileSdk").get().toInt()
        android.compileSdkMinor = properties.gradleProperty("androidCompileSdkMinor").get().toInt()
        android.ndkVersion = properties.gradleProperty("ndkVersion").get()
        android.defaultConfig.minSdk = properties.gradleProperty("androidMinSdk").get().toInt()
        // 产品只交付 arm64。
        android.defaultConfig.ndk.abiFilters += "arm64-v8a"
        // 允许 APK 打包 assets/mnt/** 下的隐身目录元数据文件 `.metadata`（AGP 默认 `.*` 会静默跳过点文件）。
        android.androidResources.ignoreAssetsPattern =
            "!.svn:!.git:!.ds_store:!*.scc:<dir>_*:!CVS:!thumbs.db:!picasa.ini:!*~"
        android.compileOptions.sourceCompatibility = JavaVersion.VERSION_17
        android.compileOptions.targetCompatibility = JavaVersion.VERSION_17
        // 警告即错误；依赖与 SDK 的升级提示只作信息，不检查 ChromeOS 的 ABI 支持。
        android.lint.apply {
            abortOnError = true
            warningsAsErrors = true
            checkTestSources = true
            disable += "ChromeOsAbiSupport"
            informational += setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
        }
        strictKotlin(project)
    }

    /** Handwritten Kotlin compiles without warnings. */
    fun strictKotlin(project: Project) {
        project.tasks.withType<KotlinCompilationTask<*>>().configureEach {
            compilerOptions.allWarningsAsErrors.set(true)
        }
    }
}
