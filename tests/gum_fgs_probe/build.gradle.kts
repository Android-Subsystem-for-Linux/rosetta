plugins {
    alias(libs.plugins.android.application)
}

android {
    namespace = "com.github.rosetta.gumprobe"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.github.rosetta.gumprobe"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "1.0"
    }

    sourceSets.getByName("main").jniLibs.srcDir("build/generated/jniLibs")
}

val stageGumProbeNative by tasks.registering(Copy::class) {
    from(file("../../.tools/target/aarch64-linux-android/debug/liba64shim.so"))
    from(file("../../.tools/target/aarch64-linux-android/debug/libgoprobe.so"))
    into(layout.buildDirectory.dir("generated/jniLibs/arm64-v8a"))
}

tasks.matching { it.name == "mergeDebugJniLibFolders" }.configureEach {
    dependsOn(stageGumProbeNative)
}
