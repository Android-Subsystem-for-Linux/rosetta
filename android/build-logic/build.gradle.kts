plugins {
    `kotlin-dsl`
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

dependencies {
    // 由使用方构建的插件 classpath 提供，与根项目 `apply false` 声明的版本一致。
    compileOnly(libs.android.gradle.plugin)
    compileOnly(libs.kotlin.gradle.plugin)
}

gradlePlugin {
    plugins {
        register("androidLibrary") {
            id = "build.android.library"
            implementationClass = "buildlogic.AndroidLibraryPlugin"
        }
        register("androidApplication") {
            id = "build.android.application"
            implementationClass = "buildlogic.AndroidApplicationPlugin"
        }
        register("jvm") {
            id = "build.jvm"
            implementationClass = "buildlogic.JvmPlugin"
        }
        register("bazelToolchain") {
            id = "build.bazel.toolchain"
            implementationClass = "buildlogic.BazelToolchainPlugin"
        }
    }
}
