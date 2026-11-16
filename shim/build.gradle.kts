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

// cargo 由根项目解析：local.properties 的 cargo.bin 优先，缺失时按构建 PATH、登录 shell 发现。
val cargoBin = rootProject.extra["cargoBin"] as String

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

    defaultConfig {
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        consumerProguardFiles("consumer-rules.pro")
        ndk { abiFilters += "arm64-v8a" }
        externalNativeBuild {
            cmake {
                targets += "shim_jni"
                // Corrosion 的 CARGO_EXECUTABLE 是 CMake cache 变量，传入后不再靠 PATH 查找。
                arguments += "-DCARGO_EXECUTABLE=$cargoBin"
            }
        }
    }

    externalNativeBuild {
        cmake {
            path = file("CMakeLists.txt")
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
    description = "Test the new shim compiler on the host."
    commandLine(cargoBin, "test", "--locked", "--manifest-path", "Cargo.toml")
}

val checkExecutionAbi = tasks.register<Exec>("checkExecutionAbi") {
    group = "verification"
    description = "Compare the generated /dev/shim Go constants with shim/abi/execution.rs."
    commandLine(
        cargoBin,
        "run",
        "--locked",
        "--manifest-path",
        "tools/xta64-bindings/Cargo.toml",
        "--",
        "go",
        rootProject.file("core/pkg/sentry/extensions/shim/abi_generated.go").absolutePath,
        "--check",
    )
}

val checkHostedAbi = tasks.register<Exec>("checkHostedAbi") {
    group = "verification"
    description = "Compare the generated hosted ABI with the current Go declarations."
    commandLine("python3", "tools/abi/generate.py", "--check")
    mustRunAfter(":core:generateGoProto")
}

tasks.named("check") { dependsOn(cargoTest, checkExecutionAbi, checkHostedAbi) }
