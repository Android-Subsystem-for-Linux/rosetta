plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose.compiler)
    alias(libs.plugins.kotlin.serialization)
}

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // Report upgrade suggestions without treating dependency age as a code defect.
        // Product execution and bundled native dependencies are arm64 only.
        disable += "ChromeOsAbiSupport"
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    ndkVersion = providers.gradleProperty("ndkVersion").get()
    namespace = "com.github.rosetta.app"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        ndk { abiFilters += "arm64-v8a" }
        targetSdk = providers.gradleProperty("androidTargetSdk").get().toInt()
        versionCode = 1
        versionName = "1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    buildFeatures {
        compose = true
    }
    // 每个 Worker 都是独立的 AMS 进程。dex 以不压缩、页对齐方式打包,ART
    // 直接映射 APK 内的 dex,每次进程出生不再解压数十 MB 的类文件。
    packaging {
        dex { useLegacyPackaging = false }
    }
}

dependencies {
    implementation(project(":workers"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.core.splashscreen)
    implementation(libs.material)
    /* Compose 控制台。 */
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.kotlinx.serialization.json)
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
    androidTestImplementation(libs.androidx.room.runtime)
    androidTestImplementation(libs.androidx.lifecycle.runtime.ktx)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}
