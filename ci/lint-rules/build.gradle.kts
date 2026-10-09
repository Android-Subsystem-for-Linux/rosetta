plugins {
    kotlin("jvm")
    alias(libs.plugins.kotlin.kapt)
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
        allWarningsAsErrors.set(true)
    }
}
tasks.withType<JavaCompile>().configureEach {
    sourceCompatibility = "17"
    targetCompatibility = "17"
}

// Each lint engine ships its own compiler/IntelliJ runtime; tests must not mix them.
val androidLintTests = sourceSets.create("androidLintTest") {
    compileClasspath += sourceSets["main"].output
    runtimeClasspath += sourceSets["main"].output
}

dependencies {
    compileOnly(libs.detekt.api)
    compileOnly(libs.android.lint.api)
    compileOnly(libs.auto.service.annotations)
    kapt(libs.auto.service)
    testImplementation(libs.detekt.api)
    testImplementation(libs.detekt.test.utils)
    testImplementation(kotlin("test"))
    add(androidLintTests.implementationConfigurationName, libs.android.lint.api)
    add(androidLintTests.implementationConfigurationName, libs.android.lint.tests)
    add(androidLintTests.implementationConfigurationName, libs.kotlinx.coroutines.core)
    add(androidLintTests.implementationConfigurationName, libs.junit)
}

tasks.register<Test>("androidLintTest") {
    description = "Test the custom Android Lint rules."
    testClassesDirs = androidLintTests.output.classesDirs
    classpath = androidLintTests.runtimeClasspath
    shouldRunAfter("test")
}
tasks.named("check") { dependsOn("androidLintTest") }

tasks.named<Jar>("jar") {
    manifest.attributes("Lint-Registry-v2" to "com.github.rosetta.lint.RosettaIssueRegistry")
}
