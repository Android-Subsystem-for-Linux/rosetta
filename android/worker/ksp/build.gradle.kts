plugins {
    id("build.jvm")
    alias(libs.plugins.ksp) // @AutoService 注册生成(禁手写 services 文件)
}

dependencies {
    implementation(libs.ksp.api)
    // Kotlin source generation uses KotlinPoet; the manifest uses the JDK XML API.
    implementation(libs.kotlinpoet.ksp)
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
    // 注解独立模块双端依赖:消费方与生成方共用同一注解类，处理器直接引用类取 FQN。
    implementation(project(":worker:annotations"))
    testImplementation(kotlin("test"))
}
