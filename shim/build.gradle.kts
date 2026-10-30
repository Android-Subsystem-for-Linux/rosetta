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
    implementation(variantOf(libs.jna) { artifactType("aar") })
}

val cargoTest = tasks.register<Exec>("cargoTest") {
    group = "verification"
    description = "Test the new shim compiler on the host."
    commandLine("cargo", "test", "--locked", "--manifest-path", "Cargo.toml")
}

val x64rtBuild = tasks.register<Exec>("x64rtBuild") {
    group = "verification"
    description = "Build the Box64 compatibility layer with the shim gate."
    commandLine(
        "python3",
        "x64rt/tools/build.py",
        layout.buildDirectory.dir("x64rt").get().asFile.absolutePath,
    )
}

val x64rtTest = tasks.register<Exec>("x64rtTest") {
    group = "verification"
    description = "Check the generated x64emu_t layout against the x64rt build."
    dependsOn(x64rtBuild)
    if (file("/Library/Developer/CommandLineTools/usr/lib").exists()) {
        environment("LIBCLANG_PATH", "/Library/Developer/CommandLineTools/usr/lib")
    }
    val x64rtDirectory = layout.buildDirectory.dir("x64rt").get().asFile.absolutePath
    commandLine(
        "cargo",
        "run",
        "--locked",
        "--manifest-path",
        "tools/x64rt-bindings/Cargo.toml",
        "--",
        "layout",
        "$x64rtDirectory/build/compile_commands.json",
        "abi/x64emu.rs",
        "--check",
    )
}

val checkHostedAbi = tasks.register<Exec>("checkHostedAbi") {
    group = "verification"
    description = "Compare the generated hosted ABI with the current Go declarations."
    commandLine("python3", "tools/abi/generate.py", "--check")
    mustRunAfter(":core:generateGoProto")
}

tasks.named("check") { dependsOn(cargoTest, x64rtTest, checkHostedAbi) }
