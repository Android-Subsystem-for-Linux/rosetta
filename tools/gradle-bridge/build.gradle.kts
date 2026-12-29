import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    `kotlin-dsl`
    `java-gradle-plugin`
}

layout.buildDirectory.set(file("../../.ide/build/gradle-bridge"))

val versionsFile = file("../../bazel/toolchains/android_versions.bzl")
val versionText = versionsFile.readText(Charsets.UTF_8)

fun bzlString(name: String): String = Regex("""^$name\s*=\s*"([^"]+)"""", RegexOption.MULTILINE)
    .find(versionText)
    ?.groupValues
    ?.get(1)
    ?: error("Missing $name in ${versionsFile.absolutePath}")

val agpVersion = bzlString("AGP_VERSION")
val kotlinVersion = bzlString("KOTLIN_VERSION")

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
        allWarningsAsErrors.set(true)
        extraWarnings.set(true)
    }
}

dependencies {
    implementation("com.android.tools.build:gradle:$agpVersion")
    implementation("org.jetbrains.kotlin:kotlin-gradle-plugin:$kotlinVersion")
    implementation("org.jetbrains.kotlin:compose-compiler-gradle-plugin:$kotlinVersion")
    implementation("org.jetbrains.kotlin:kotlin-serialization:$kotlinVersion")
    implementation("com.google.code.gson:gson:2.15.0")
    testImplementation("junit:junit:4.13.2")
}

gradlePlugin {
    plugins {
        register("bazelIde") {
            id = "build.bazel.ide"
            implementationClass = "buildbridge.BazelIdeSettingsPlugin"
        }
    }
}
