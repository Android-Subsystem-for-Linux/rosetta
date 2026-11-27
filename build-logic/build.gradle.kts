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
    implementation(libs.commons.compress)
    implementation(libs.xz)
}

gradlePlugin {
    plugins {
        register("toolchain") {
            id = "rosetta.toolchain"
            implementationClass = "com.github.rosetta.gradle.ToolchainPlugin"
        }
        register("androidLibrary") {
            id = "rosetta.android.library"
            implementationClass = "com.github.rosetta.gradle.AndroidLibraryPlugin"
        }
        register("androidApplication") {
            id = "rosetta.android.application"
            implementationClass = "com.github.rosetta.gradle.AndroidApplicationPlugin"
        }
        register("jvm") {
            id = "rosetta.jvm"
            implementationClass = "com.github.rosetta.gradle.JvmPlugin"
        }
    }
}
