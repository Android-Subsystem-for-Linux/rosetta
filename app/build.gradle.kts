import com.android.build.api.artifact.SingleArtifact
import com.github.rosetta.gradle.GenerateSplashPortraits
import com.github.rosetta.gradle.GeneratedDirectory
import com.github.rosetta.gradle.GoExec
import com.github.rosetta.gradle.OciImage
import com.github.rosetta.gradle.PnpmExec

plugins {
    id("rosetta.android.application")
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
}

android {
    namespace = "com.github.rosetta.app"

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        versionCode = 1
        versionName = "1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildFeatures { compose = true }
    // 每个 Worker 都是独立的 AMS 进程。dex 以不压缩、页对齐方式打包,ART
    // 直接映射 APK 内的 dex,每次进程出生不再解压数十 MB 的类文件。
    packaging {
        dex { useLegacyPackaging = false }
    }
}

val bazelAndroidTestDep = configurations.dependencyScope("bazelAndroidTestDep")
val bazelAndroidTestBundle = configurations.resolvable("bazelAndroidTestBundle") {
    extendsFrom(bazelAndroidTestDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("bazel-android-test-bundle"))
}

dependencies {
    bazelAndroidTestDep(project(":"))
    implementation(project(":core"))
    implementation(project(":audiosys"))
    implementation(project(":displaysys"))
    implementation(project(":devtools"))
    implementation(project(":uds"))
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.activity.ktx)
    implementation(libs.androidx.compose.foundation)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.core.splashscreen)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.window)
    implementation(libs.geckoview)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.okhttp)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

val repository = rootProject.layout.projectDirectory

// 内置的 Arcane 管理界面：Svelte 前端编入 linux/arm64 Go 后端，再打包为单层 OCI 镜像。
// 构建在副本里进行，pnpm 依赖、前端生成物与 go:embed 读取的 dist 都留在构建目录，子模块只读。
val arcane = repository.dir("3rdparty/arcane")
val arcaneTree = layout.buildDirectory.dir("arcane")
val arcaneBuildOutputs = listOf(
    "**/node_modules/**",
    "frontend/.svelte-kit/**",
    "frontend/build/**",
    "frontend/src/lib/paraglide/**",
    "frontend/project.inlang/cache/**",
    "backend/frontend/dist/**",
)
val pnpmPackage = "pnpm@12.22.0"
val arcaneLock = arcane.files(
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "frontend/package.json",
)

fun arcaneGit(vararg arguments: String) = providers.exec {
    commandLine("git", "-C", arcane.asFile.path, *arguments)
}.standardOutput.asText.map { it.trim() }

val syncArcane = tasks.register<Sync>("syncArcane") {
    description = "Copy the Arcane sources into the build directory."
    from(arcane) { exclude(arcaneBuildOutputs) }
    into(arcaneTree)
    // 依赖与增量缓存跨构建保留，由 pnpm 与 vite 自己判断是否过期。
    preserve { include(arcaneBuildOutputs) }
}

val installArcaneFrontend = tasks.register<PnpmExec>("installArcaneFrontend") {
    description = "Install the Arcane frontend dependencies from its lockfile."
    dependsOn(syncArcane)
    pnpm.set(pnpmPackage)
    workingDir(arcaneTree)
    args("install", "--frozen-lockfile", "--filter", "./frontend...")
    inputs.files(arcaneLock)
    outputs.file(arcaneTree.map { it.file("node_modules/.modules.yaml") })
}

val buildArcaneFrontend = tasks.register<PnpmExec>("buildArcaneFrontend") {
    description = "Build the Arcane frontend into the backend's embedded dist directory."
    dependsOn(syncArcane, installArcaneFrontend)
    pnpm.set(pnpmPackage)
    workingDir(arcaneTree)
    environment("NODE_OPTIONS", "--max-old-space-size=4096")
    args("--filter", "./frontend", "run", "build")
    val sources = arcane.asFileTree.matching {
        include("frontend/**")
        exclude(arcaneBuildOutputs)
    }
    inputs.files(sources, arcaneLock).withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.dir(arcaneTree.map { it.dir("backend/frontend/dist") })
}

// go build 自己判断后端是否过期；产物不变时镜像任务保持最新。
val buildArcaneBackend = tasks.register<GoExec>("buildArcaneBackend") {
    description = "Build the Arcane backend for linux/arm64 with the frontend embedded."
    dependsOn(syncArcane, buildArcaneFrontend)
    workingDir(arcaneTree.map { it.dir("backend") })
    environment(
        mapOf(
            "CGO_ENABLED" to "0",
            "GOOS" to "linux",
            "GOARCH" to "arm64",
            "GOFLAGS" to "-buildvcs=false",
        ),
    )
    val binary = layout.buildDirectory.file("intermediates/arcane/arcane")
    // 与上游发布相同，注入 release 版本号：非 release 版本会改用开发版图标并在界面显示 dev。
    val version = arcane.file("frontend/package.json").asFile.readText()
        .let { Regex("\"version\":\\s*\"([^\"]+)\"").find(it)!!.groupValues[1] }
    val revision = arcaneGit("rev-parse", "HEAD").get()
    val ldflags = "-w -s -X getarcane.dev/arcane/v3/internal/config.Version=$version " +
        "-X getarcane.dev/arcane/v3/internal/config.Revision=$revision"
    args("build", "-ldflags", ldflags, "-trimpath", "-o", binary.get().asFile, "./cmd/main.go")
    outputs.file(binary)
    outputs.upToDateWhen { false }
}

val buildArcaneImage = tasks.register<OciImage>("buildArcaneImage") {
    group = "build"
    description = "Package the Arcane backend as the OCI image tar bundled in the APK."
    imageName.set("ui")
    program.fileProvider(buildArcaneBackend.map { it.outputs.files.singleFile })
    programPath.set("app/arcane")
    created.set(arcaneGit("log", "-1", "--format=%cI"))
    directories.putAll(
        mapOf(
            "app/" to 0x1ED,
            "app/data/" to 0x1ED,
            "builds/" to 0x1ED,
            "etc/" to 0x1ED,
            "etc/ssl/" to 0x1ED,
            "etc/ssl/certs/" to 0x1ED,
            "tmp/" to 0x3FF,
            "var/" to 0x1ED,
            "var/run/" to 0x1ED,
        ),
    )
    files.putAll(
        mapOf(
            "etc/passwd" to
                "root:x:0:0:root:/root:/sbin/nologin\narcane:x:2000:2000:arcane:/app:/sbin/nologin\n",
            "etc/group" to "root:x:0:\narcane:x:2000:\n",
            "etc/nsswitch.conf" to "hosts: files dns\n",
        ),
    )
    environment.addAll(
        "PATH=/app:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
        "ARCANE_PORT=3552",
        "ARCANE_ENVIRONMENT=production",
        "ARCANE_IN_CONTAINER=true",
    )
    exposedPorts.add("3552/tcp")
    volumes.add("/app/data")
    workingDirectory.set("/app")
    intermediateDirectory.set(layout.buildDirectory.dir("intermediates/arcane-image"))
    outputDirectory.set(layout.buildDirectory.dir("generated/arcaneAssets"))
}

androidComponents.onVariants { variant ->
    variant.sources.assets?.addGeneratedSourceDirectory(buildArcaneImage, OciImage::outputDirectory)
    // ui-image.tar already holds a gzip-compressed OCI layer blob; skip APK re-compression.
    variant.androidResources.noCompress.add("assets/ui-image.tar")
    variant.androidResources.noCompress.addAll(
        variant.artifacts.get(SingleArtifact.ASSETS).map { merged ->
            val root = merged.asFile
            root.resolve("mnt").walkTopDown().filter { it.isFile }
                .map { "assets/" + it.relativeTo(root).invariantSeparatorsPath }.sorted().toList()
        },
    )

    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val generate = tasks.register<GenerateSplashPortraits>("generate${name}SplashPortraits") {
        // 静帧原件归档在 docs/design, 移动或清理该目录会改变 App 的构建输入。
        portrait.set(repository.file("docs/design/mascot-splash-still.png"))
    }
    variant.sources.res?.addGeneratedSourceDirectory(
        generate,
        GenerateSplashPortraits::resourceDirectory,
    )
    variant.androidTest?.let { androidTest ->
        val stageTestAssets = tasks.register<GeneratedDirectory>("stage${name}AndroidTestAssets") {
            description = "Stage Bazel android_test assets (busybox-aarch64) for ${variant.name}."
            from(
                bazelAndroidTestBundle.flatMap { config ->
                    config.elements.map { elements ->
                        elements.single().asFile.resolve("app-androidTest/assets")
                    }
                },
            )
        }
        androidTest.sources.assets?.addGeneratedSourceDirectory(
            stageTestAssets,
            GeneratedDirectory::outputDirectory,
        )
    }
}
