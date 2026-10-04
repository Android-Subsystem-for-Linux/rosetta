plugins { alias(libs.plugins.android.application) }

android {
    namespace = "com.github.rosetta.dbtprobe"
    compileSdk = 36
    ndkVersion = "30.0.16248370"
    defaultConfig {
        applicationId = "com.github.rosetta.dbtprobe"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "1.0"
        ndk { abiFilters += "arm64-v8a" }
        externalNativeBuild { cmake { targets += "stage_probe_native" } }
    }
    externalNativeBuild { cmake { path = file("CMakeLists.txt") } }
    buildFeatures { aidl = true }
    sourceSets.getByName("main").jniLibs.srcDir("build/generated/jni")
}

tasks.matching { it.name == "mergeDebugJniLibFolders" }.configureEach { dependsOn("externalNativeBuildDebug") }
