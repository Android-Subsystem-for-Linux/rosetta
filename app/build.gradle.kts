plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose.compiler)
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
    compileSdk {
        version = release(36)
    }

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        minSdk = 26
        ndk { abiFilters += "arm64-v8a" }
        targetSdk = 36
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
}

dependencies {
    implementation(project(":processes"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.material)
    /* Compose 控制台。 */
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
    androidTestImplementation(libs.androidx.room.runtime)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}
