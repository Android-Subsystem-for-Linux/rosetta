plugins {
    kotlin("jvm")
    alias(libs.plugins.kotlin.kapt)
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_11)
        allWarningsAsErrors.set(true)
    }
}
tasks.withType<JavaCompile>().configureEach {
    sourceCompatibility = "11"
    targetCompatibility = "11"
}

dependencies {
    compileOnly(libs.detekt.api)
    compileOnly(libs.auto.service.annotations)
    kapt(libs.auto.service)
    testImplementation(libs.detekt.api)
    testImplementation(libs.detekt.test.utils)
    testImplementation(kotlin("test"))
}
