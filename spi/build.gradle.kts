plugins {
    id("rosetta.android.library")
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

android {
    namespace = "com.github.rosetta.spi"

    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
    }
    buildFeatures { aidl = true }
}

dependencies {
    api(libs.kotlinx.coroutines.core)
    api(libs.kotlinx.serialization.json)
}
