import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.FileSystemOperations
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction

plugins {
    alias(libs.plugins.android.library)
}

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // The approved native architecture is arm64 only; x86_64 requires user authorization.
        disable += "ChromeOsAbiSupport"
        // Report upgrade suggestions without treating dependency age as a code defect.
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    namespace = "com.github.rosetta.a64shim"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()

    defaultConfig {
        /* 原生构建和运行均从 API 26 起支持。 */
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        consumerProguardFiles("consumer-rules.pro")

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
        // AGP 的 release 原生类型默认是 RelWithDebInfo。按变体隔离
        // 交付目录,避免一次 release 编译覆盖下一次 debug 的 JNI 输入。
        getByName("debug").jniLibs.directories.add("build/generated/jni/Debug")
        getByName("release").jniLibs.directories.add("build/generated/jni/RelWithDebInfo")
    }
}

abstract class StageUniFFIBindings : DefaultTask() {
    @get:InputDirectory abstract val nativeOutput: DirectoryProperty

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val files: FileSystemOperations

    @TaskAction fun stage() {
        files.sync {
            from(nativeOutput)
            into(outputDirectory)
        }
    }
}

/* 向 AGP 声明生成者及输出,让 Kotlin 源发现和增量快照发生在生成后。
 * 两种构建类型各自拥有输出,不往手写源码树写文件。 */
androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val nativeType = if (variant.buildType == "release") {
        "RelWithDebInfo"
    } else {
        variant.buildType.orEmpty().replaceFirstChar { it.uppercaseChar() }
    }
    val generate = tasks.register<StageUniFFIBindings>("stage${name}UniFFIBindings") {
        description = "Stage ${variant.name} UniFFI Kotlin bindings."
        dependsOn("externalNativeBuild$name")
        nativeOutput.set(layout.buildDirectory.dir("generated/uniffi/$nativeType"))
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        generate,
        StageUniFFIBindings::outputDirectory,
    )
}

dependencies {
    implementation(libs.androidx.annotation)
    /* uniffi Kotlin 后端走 JNA;Android 需 @aar 产物(内含 per-ABI libjnidispatch)。 */
    implementation(variantOf(libs.jna) { artifactType("aar") })
}
