import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.GeneratedDirectory

plugins {
    id("rosetta.android.library")
    id("rosetta.toolchain")
}

// Corrosion 在 CMake 配置时把 rustc 解析成具体工具链并写进缓存，AGP 只在参数变化时重新配置。
// 由 rust-toolchain.toml 选出的工具链目录作为参数传入，换工具链时 libshim 随之重新配置。
val rustToolchain = toolchain.flatMap { tools ->
    providers.exec {
        commandLine(
            File(tools.cargo).resolveSibling("rustc").absolutePath,
            "--print",
            "sysroot",
        )
        workingDir(rootDir)
    }.standardOutput.asText.map { it.trim() }
}

android {
    namespace = "com.github.rosetta.shim"

    defaultConfig {
        consumerProguardFiles("consumer-rules.pro")
        externalNativeBuild {
            cmake {
                targets += "shim_jni"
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

androidComponents.onVariants { variant ->
    // 工具都以绝对路径惰性传入 CMake：配置期不触发外部进程，且不依赖 IDE 或 daemon 的 PATH。
    // build.rs 用 go 从 core 的 systrap 副本生成共享内存布局。
    variant.externalNativeBuild?.arguments?.addAll(
        rustToolchain.map {
            listOf(
                "-DRust_COMPILER=$it/bin/rustc",
                "-DRust_CARGO=$it/bin/cargo",
            )
        },
    )
    variant.externalNativeBuild?.arguments?.add(
        toolchain.map { "-DGO_EXECUTABLE=${it.go}" },
    )
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val nativeType = if (variant.buildType == "release") {
        "RelWithDebInfo"
    } else {
        variant.buildType.orEmpty().replaceFirstChar { it.uppercaseChar() }
    }
    val generate = tasks.register<GeneratedDirectory>("stage${name}UniFFIBindings") {
        description = "Stage ${variant.name} UniFFI Kotlin bindings."
        dependsOn("externalNativeBuild$name")
        from(layout.buildDirectory.dir("generated/uniffi/$nativeType"))
    }
    variant.sources.kotlin?.addGeneratedSourceDirectory(
        generate,
        GeneratedDirectory::outputDirectory,
    )
}

dependencies {
    implementation(libs.androidx.annotation)
    implementation(libs.kotlinx.coroutines.core)
    implementation(variantOf(libs.jna) { artifactType("aar") })
}

val clippy = listOf("--package", "shim", "--locked", "--all-targets", "--", "-D", "warnings")
val clippyHost = tasks.register<CargoExec>("clippyHost") {
    description = "Clippy for shim on the host."
    args(listOf("clippy") + clippy)
}
val clippyAndroid = tasks.register<CargoExec>("clippyAndroid") {
    description = "Clippy for shim on Android arm64."
    android = true
    args(listOf("clippy", "--target", "aarch64-linux-android") + clippy)
}
tasks.register("clippy") {
    group = "verification"
    description = "Clippy for shim on the host and on Android arm64."
    dependsOn(clippyHost, clippyAndroid)
}

val cargoTest = tasks.register<CargoExec>("cargoTest") {
    group = "verification"
    description = "Test the shim compiler on the host."
    args("test", "--locked", "--manifest-path", "Cargo.toml")
}

tasks.named("check") { dependsOn(cargoTest) }
