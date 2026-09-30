plugins {
    alias(libs.plugins.android.library)
}

android {
    namespace = "com.github.rosetta.a64shim"
    compileSdk = 36

    defaultConfig {
        /* 原生构建和运行均从 API 26 起支持。 */
        minSdk = 26

        /* a64shim 当前只支持 arm64。 */
        ndk { abiFilters += "arm64-v8a" }

        externalNativeBuild {
            cmake {
                /* 单目标驱动:cdylib 拷贝进 jniLibs + uniffi Kotlin 生成。 */
                targets += "a64shim_jni"
            }
        }
    }

    externalNativeBuild {
        cmake {
            path = file("CMakeLists.txt")
        }
    }

    sourceSets {
        getByName("main") {
            /* cdylib 落点(build/generated/jni/<abi>/liba64shim.so)。 */
            jniLibs.srcDir("build/generated/jni")
        }
    }
}

/* uniffi 绑定由 externalNativeBuild 在构建期生成——Kotlin 编译必须排在其后,
 * 否则生成目录在编译时为空,AAR 的 classes.jar 永远缺 uniffi 类。 */
tasks.matching { it.name == "compileDebugKotlin" || it.name == "compileReleaseKotlin" }
    .configureEach {
        dependsOn(if (name.contains("Debug")) "externalNativeBuildDebug"
                  else "externalNativeBuildRelease")
    }

dependencies {
    /* uniffi Kotlin 后端走 JNA;Android 需 @aar 产物(内含 per-ABI libjnidispatch)。 */
    implementation("net.java.dev.jna:jna:${libs.versions.jna.get()}@aar")
}
