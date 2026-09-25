plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose.compiler)
}

android {
    ndkVersion = providers.gradleProperty("ndkVersion").get() /* AGP 内建定位:sdk/ndk/<版本>;钉版单一定义 = gradle.properties */
    namespace = "com.github.rosetta.app"
    compileSdk {
        version = release(36)
    }

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        minSdk = 26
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
                "proguard-rules.pro"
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
    implementation(project(":workers")) // M4:AIDL 客户端面(零兼容层本体;gomobile 产物经 services 内敛传递——见彼侧 extractGobind)
    implementation(libs.androidx.core.ktx)
    implementation(libs.material)
    /* Compose(ADR-0011) */
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    /* Shizuku 已废除(ADR-0019 决策 5;ADR-0020 清尾)——借壳模型的
     * service 组件壳天然免疫幻影进程杀手,无需外部授权 */
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
}
