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

/* 生产 C ABI(libgoprobe 动态依赖)与探针 JNI(已剥离到 a64shim-probes)。
 * liba64shim.so 来自 :a64shim gradle 模块(corrosion cdylib);
 * liba64shim_probes.so 与 libgoprobe.so 走手工构建(见 README)。 */
val stageGumProbeNative by tasks.registering(Copy::class) {
    from(file("../../a64shim/build/generated/jni/arm64-v8a/liba64shim.so"))
    from(file("../../a64shim/probes/target/aarch64-linux-android/debug/liba64shim_probes.so"))
    from(file("../../.tools/target/aarch64-linux-android/debug/libgoprobe.so"))
    into(layout.buildDirectory.dir("generated/jniLibs/arm64-v8a"))
}

tasks.named("stageGumProbeNative") {
    dependsOn(":a64shim:buildCMakeDebug[arm64-v8a][a64shim_jni]")
}

tasks.matching { it.name == "mergeDebugJniLibFolders" }.configureEach {
    dependsOn(stageGumProbeNative)
}
