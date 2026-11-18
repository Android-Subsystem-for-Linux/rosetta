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

// cargo 与 go 由根项目解析：local.properties 优先，缺失时按构建 PATH、登录 shell 发现。
// build.rs 用 go 从 core 的 systrap 副本生成共享内存布局。
val cargoBin = rootProject.extra["cargoBin"] as String
val goBin = rootProject.extra["goBin"] as String

// Corrosion 在 CMake 配置时把 rustc 解析成具体工具链并写进缓存，AGP 只在参数变化时重新配置。
// 由 rust-toolchain.toml 选出的工具链目录作为参数传入，换工具链时 libshim 随之重新配置。
val rustToolchain = providers.exec {
    commandLine(File(cargoBin).resolveSibling("rustc").absolutePath, "--print", "sysroot")
    workingDir(rootDir)
}.standardOutput.asText.get().trim()

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // 只交付 Android arm64；其他 ABI 不在本次产品接缝范围内。
        disable += "ChromeOsAbiSupport"
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    namespace = "com.github.rosetta.shim"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    ndkVersion = providers.gradleProperty("ndkVersion").get()

    defaultConfig {
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        consumerProguardFiles("consumer-rules.pro")
        ndk { abiFilters += "arm64-v8a" }
        externalNativeBuild {
            cmake {
                targets += "shim_jni"
                // 工具都以绝对路径传入 CMake，配置结果不依赖 IDE 或 daemon 的 PATH。
                arguments +=
                    listOf(
                        "-DRust_COMPILER=$rustToolchain/bin/rustc",
                        "-DRust_CARGO=$rustToolchain/bin/cargo",
                        "-DGO_EXECUTABLE=$goBin",
                    )
            }
        }
    }

    externalNativeBuild {
        cmake {
            path = file("CMakeLists.txt")
            version = providers.gradleProperty("cmakeVersion").get()
        }
    }

    sourceSets {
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
    implementation(libs.kotlinx.coroutines.core)
    implementation(variantOf(libs.jna) { artifactType("aar") })
}

val cargoTest = tasks.register<Exec>("cargoTest") {
    group = "verification"
    description = "Test the shim compiler on the host."
    environment("GO", goBin)
    commandLine(cargoBin, "test", "--locked", "--manifest-path", "Cargo.toml")
}

tasks.named("check") { dependsOn(cargoTest) }
