plugins {
    id("build.android.library")
    id("build.hilt")
}

android {
    namespace = "com.github.rosetta.startup.hilt"

    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
    }
}

dependencies {
    api(project(":startup:core"))
    api(libs.hilt.android)
}
