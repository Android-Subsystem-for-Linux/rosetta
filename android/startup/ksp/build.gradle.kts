plugins {
    id("build.jvm")
    alias(libs.plugins.ksp)
}

dependencies {
    implementation(project(":startup:annotations"))
    implementation(libs.ksp.api)
    implementation(libs.kotlinpoet.ksp)
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)

    testImplementation(libs.junit)
    testImplementation(libs.kctfork.ksp)
    testImplementation(libs.kotlinx.coroutines.core)
}
