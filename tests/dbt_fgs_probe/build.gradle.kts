plugins { alias(libs.plugins.android.application) }

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // The approved native architecture is arm64 only; x86_64 requires user authorization.
        disable += "ChromeOsAbiSupport"
        // Report upgrade suggestions without treating dependency age as a code defect.
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    namespace = "com.github.rosetta.dbtprobe"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    ndkVersion = "30.0.16248370"
    defaultConfig {
        applicationId = "com.github.rosetta.dbtprobe"
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        targetSdk = providers.gradleProperty("androidTargetSdk").get().toInt()
        versionCode = 1
        versionName = "1.0"
        ndk { abiFilters += "arm64-v8a" }
        externalNativeBuild { cmake { targets += "stage_probe_native" } }
    }
    externalNativeBuild { cmake { path = file("CMakeLists.txt") } }
    buildFeatures { aidl = true }
    sourceSets.getByName("main").jniLibs.directories.add("build/generated/jni")
}

tasks.matching {
    it.name == "mergeDebugJniLibFolders"
}.configureEach { dependsOn("externalNativeBuildDebug") }
