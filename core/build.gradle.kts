plugins {
    alias(libs.plugins.android.library)
}

android {
    namespace = "com.github.rosetta.core"
    compileSdk = 36
    ndkVersion = providers.gradleProperty("ndkVersion").get()

    defaultConfig {
        minSdk = 26
        ndk { abiFilters += "arm64-v8a" }
    }
}
