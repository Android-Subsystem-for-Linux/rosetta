plugins {
    id("rosetta.jvm")
    alias(libs.plugins.ksp) // @AutoService 注册生成(禁手写 services 文件)
}

dependencies {
    implementation(libs.ksp.api)
    // Kotlin source generation uses KotlinPoet; the manifest uses the JDK XML API.
    implementation(libs.kotlinpoet.ksp)
    compileOnly(libs.auto.service.annotations)
    ksp(libs.auto.service.ksp)
    // 注解独立模块双端依赖:消费方(core)与生成方(本模块)共用同一
    // 注解类——处理器直接引用类取 FQN,禁硬编码字符串(拆模块的意义)。
    implementation(project(":annotations"))
    testImplementation(kotlin("test"))
}
