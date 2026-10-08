plugins {
    // 版本随根构建已有的 Kotlin 插件线(kotlin-android 带上 classpath;
    // 目录别名另带版本号会撞"已在 classpath"校验,实测)
    kotlin("jvm")
    alias(libs.plugins.kotlin.kapt) // @AutoService 注册生成(禁手写 services 文件)
}

kotlin {
    // 不锁 toolchain(宿主只有一条 JDK;工具链仓库未配置)——jvmTarget
    // 只定 classfile 版本,处理器类由编译期 JDK 加载,向前兼容
    compilerOptions {
        allWarningsAsErrors.set(true)
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_11)
    }
}

// compileJava 默认跟宿主 JDK(21)——与 kotlin jvmTarget 对齐防校验失败
tasks.withType<JavaCompile>().configureEach {
    sourceCompatibility = "11"
    targetCompatibility = "11"
}

dependencies {
    implementation(libs.ksp.api)
    // Kotlin source generation uses KotlinPoet; the manifest uses the JDK XML API.
    implementation(libs.kotlinpoet.ksp)
    compileOnly(libs.auto.service.annotations)
    kapt(libs.auto.service)
    // 注解独立模块双端依赖:消费方(services)与生成方(本模块)共用同一
    // 注解类——处理器直接引用类取 FQN,禁硬编码字符串(拆模块的意义)。
    implementation(project(":annotations"))
    testImplementation(kotlin("test"))
}
