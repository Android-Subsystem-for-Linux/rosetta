plugins {
    `kotlin-dsl`
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

gradlePlugin {
    plugins {
        register("bazelToolchain") {
            id = "build.bazel.toolchain"
            implementationClass = "buildlogic.bazel.BazelToolchainPlugin"
        }
    }
}
