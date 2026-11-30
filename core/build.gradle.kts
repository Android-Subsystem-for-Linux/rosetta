import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.ExtractJavaSources
import com.github.rosetta.gradle.GeneratedDirectory
import com.github.rosetta.gradle.GoExec
import com.github.rosetta.gradle.GoLint
import com.github.rosetta.gradle.GomobileBind
import com.github.rosetta.gradle.RuntimeAssets
import com.github.rosetta.gradle.ToolExec

plugins {
    id("rosetta.android.library")
    id("rosetta.toolchain")
    alias(libs.plugins.ksp)
    alias(libs.plugins.kotlin.serialization)
    /* AGP 内置 Kotlin 已在 classpath,parcelize 插件按裸 id 应用(不带版本)。 */
    id("org.jetbrains.kotlin.plugin.parcelize")
}

ksp {
    arg(
        "manifest.out",
        layout.buildDirectory.file("generated/manifest/ksp/AndroidManifest.xml")
            .get().asFile.absolutePath,
    )
}

android {
    namespace = "com.github.rosetta.core"

    defaultConfig {
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        consumerProguardFiles("consumer-rules.pro")
    }
    buildFeatures { aidl = true }
}

/* AGP 合并 KSP 生成的 Service 条目。 */
tasks.matching { it.name == "processDebugManifest" || it.name == "processReleaseManifest" }
    .configureEach {
        dependsOn(if (name.contains("Debug")) "kspDebugKotlin" else "kspReleaseKotlin")
    }

/* KSP 增量状态在构建失败后可能丢失输出目录仍自认最新——本处理器输出
 * 便宜(单文件+512 子类),一律强制重跑,杜绝陈旧状态。 */
tasks.matching { it.name == "kspDebugKotlin" || it.name == "kspReleaseKotlin" }
    .configureEach { outputs.upToDateWhen { false } }

val sysrootPayload = configurations.dependencyScope("sysrootPayload")
val sysrootPayloadFiles = configurations.resolvable("sysrootPayloadFiles") {
    extendsFrom(sysrootPayload.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("sysroot-payload"))
}

val xta64Payload = configurations.dependencyScope("xta64Payload")
val xta64PayloadFiles = configurations.resolvable("xta64PayloadFiles") {
    extendsFrom(xta64Payload.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("xta64-payload"))
}

dependencies {
    api(project(":proto")) // AIDL exposes generated types as Envelope arguments.
    implementation(project(":shim")) // executor 角色的 rust cdylib 与 uniffi 绑定
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)
    sysrootPayload(project(":sysroot")) // 公共 AArch64 glibc、动态加载器与 libgcc
    xta64Payload(project(":xta64")) // binfmt 的 x64 入口

    // UniFFI uses JNA only when an executor initializes its native binding.
    implementation(variantOf(libs.jna) { artifactType("aar") })
    implementation(libs.grpc.okhttp)
    implementation(libs.androidx.core)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.kotlinx.coroutines.core)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.androidx.room.runtime)
    implementation(libs.androidx.sqlite.framework)
    ksp(libs.androidx.room.compiler)
    compileOnly(libs.auto.service.annotations)

    ksp(project(":ksp")) // 处理器(子类 + manifest 生成)
    ksp(libs.auto.service.ksp)

    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.test.runner)
}

val repository = rootProject.layout.projectDirectory

/** Runs git in the moby submodule and returns its trimmed output. */
fun mobyGit(vararg arguments: String): String = providers.exec {
    commandLine("git", "-C", repository.dir("3rdparty/moby").asFile.path, *arguments)
}.standardOutput.asText.get().trim()

// gomobile/gobind 必须与 core 依赖的 x/mobile 同版本；其余工具在独立的 tools/ 模块中固定版本，
// 不进入产品模块的依赖图。go build 自己判断工具是否过期，并复用 Go 构建缓存。
val goTools = layout.buildDirectory.dir("go-tools")
fun goTool(name: String, module: Directory, vararg packages: String) =
    tasks.register<GoExec>(name) {
        group = "build"
        description = "Build the pinned ${packages.joinToString { it.substringAfterLast('/') }}."
        workingDir(module)
        environment("GOFLAGS", "-buildvcs=false")
        args(listOf("build", "-o", goTools.get().asFile.path + File.separator) + packages)
        outputs.files(packages.map { goTools.get().file(it.substringAfterLast('/')) })
        outputs.upToDateWhen { false }
    }
val buildGomobile = goTool(
    "buildGomobile",
    layout.projectDirectory,
    "golang.org/x/mobile/cmd/gomobile",
    "golang.org/x/mobile/cmd/gobind",
)
val buildProtoTools = goTool(
    "buildProtoTools",
    repository.dir("tools/protogen"),
    "github.com/bufbuild/buf/cmd/buf",
    "google.golang.org/protobuf/cmd/protoc-gen-go",
    "google.golang.org/grpc/cmd/protoc-gen-go-grpc",
)
val buildGolangci = goTool(
    "buildGolangci",
    repository.dir("tools/golangci"),
    "github.com/golangci/golangci-lint/v2/cmd/golangci-lint",
)

val generateGoProto = tasks.register<ToolExec>("generateGoProto") {
    group = "build"
    description = "Generate the Go protobuf and gRPC sources under core/api."
    dependsOn(buildProtoTools)
    inputs.dir(repository.dir("proto/src/main/proto"))
    inputs.file("buf.gen.yaml")
    outputs.dir("api")
    workingDir(layout.projectDirectory)
    // buf 从 PATH 找 protoc-gen-go 与 protoc-gen-go-grpc。
    searchDirectories.add(goTools.map { it.asFile.path })
    executable(goTools.get().file("buf").asFile)
    args("generate", "--template", "buf.gen.yaml")
}

val generateExecutionConstants = tasks.register<CargoExec>("generateExecutionConstants") {
    group = "build"
    description = "Generate the /dev/shim Go constants from shim/abi/src/lib.rs."
    val output = file("pkg/sentry/extensions/shim/abi_generated.go")
    inputs.file(repository.file("shim/abi/src/lib.rs"))
    inputs.dir(repository.dir("shim/tools/xta64-bindings/src"))
    outputs.file(output)
    args(
        "run",
        "--quiet",
        "--locked",
        "--manifest-path",
        repository.file("shim/tools/xta64-bindings/Cargo.toml").asFile,
        "--",
        "go",
        output,
    )
}

// checkpoint/restore 可达的树外 Sentry 包；systrap 副本沿用上游 go 分支的生成文件。
val statefulPackages = listOf(
    "core/pkg/sentry/boot",
    "core/pkg/sentry/extensions/binfmt",
    "core/pkg/sentry/extensions/ntsync",
    "core/pkg/sentry/extensions/shim",
    "core/pkg/sentry/fsimpl/decorfs",
)
val generateStateify = tasks.register<GoExec>("generateStateify") {
    group = "build"
    description = "Generate save/restore code for the out-of-tree Sentry packages."
    mustRunAfter(generateGoProto, generateExecutionConstants)
    for (path in statefulPackages) {
        inputs.files(
            repository.dir(path).asFileTree.matching {
                include("*.go")
                exclude("*_autogen*.go", "*_generated.go")
            },
        )
        outputs.files(repository.dir(path).asFileTree.matching { include("*_state_autogen.go") })
    }
    inputs.files(repository.dir("tools/stateify").asFileTree)
    args(listOf("run", "-C", repository.dir("tools/stateify").asFile.path, ".") + statefulPackages)
}

// docker-init 是 guest 内的静态 aarch64 程序，由只读的 tini 子模块用 Zig 的 musl 工具链构建。
val tini = repository.dir("3rdparty/tini")
val buildTini = tasks.register<CMakeBuild>("buildTini") {
    group = "build"
    description = "Build the static tini binary packaged as docker-init."
    sourceDirectory.set(tini)
    buildDirectory.set(layout.buildDirectory.dir("tini"))
    toolchainFile.set(layout.projectDirectory.file("cmake/docker-init.cmake"))
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    // 上游声明 cmake_minimum_required(2.8.0)，弃用提示与本构建无关。
    configureArguments.addAll("-Wno-dev", "-Wno-deprecated")
    targets.add("tini-static")
    // tini 的 CMakeLists 在配置时读取自己的 git 版本，换工具链文件时也必须重新配置。
    fresh.set(true)
    inputs.files(tini.asFileTree.matching { exclude(".git") })
        .withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property(
        "revision",
        providers.exec { commandLine("git", "-C", tini.asFile.path, "rev-parse", "HEAD") }
            .standardOutput.asText.map { it.trim() },
    )
    outputs.file(layout.buildDirectory.file("tini/tini-static"))
}
val dockerInit = tasks.register<Sync>("dockerInit") {
    description = "Stage docker-init and its license."
    from(buildTini) {
        rename { "docker-init" }
        filePermissions { unix("rwxr-xr-x") }
        into("docker")
    }
    from(tini.file("LICENSE")) {
        rename { "tini" }
        into("docker/licenses")
    }
    into(layout.buildDirectory.dir("generated/dockerInitAssets"))
}

val stageRuntimeAssets = tasks.register<RuntimeAssets>("stageRuntimeAssets") {
    sourceAssets.set(layout.projectDirectory.dir("src/main/assets"))
    generated.from(sysrootPayloadFiles, xta64PayloadFiles, dockerInit)
    outputDirectory.set(layout.projectDirectory.dir("assets/files"))
}

val generateGoSources = tasks.register("generateGoSources") {
    group = "build"
    description = "Generate every Go source and embedded resource that core compiles against."
    dependsOn(generateGoProto, generateExecutionConstants, generateStateify, stageRuntimeAssets)
}

val goSources = fileTree(layout.projectDirectory) {
    include("**/*.go")
    exclude("build/**", "api/**", "**/*_autogen*.go", "**/*_generated.go")
}
tasks.register<GoExec>("goFormat") {
    group = "formatting"
    description = "Format handwritten Go sources."
    program.set("gofmt")
    argumentProviders.add { listOf("-w") + goSources.files.map { it.absolutePath }.sorted() }
}

// The host CLI and its subcommands: rose, runsc and the Docker API forward.
val hostCommands = listOf("./cmd/rose", "./cmd/internal/...")

val goLint = tasks.register<GoLint>("goLint") {
    group = "verification"
    description = "Check Go formatting and run golangci-lint for Android arm64 and the Mac."
    dependsOn(generateGoSources)
    sources.from(goSources)
    golangci.set(buildGolangci.map { goTools.get().file("golangci-lint") })
    config.set(repository.file(".golangci.yml"))
    moduleDirectory.set(layout.projectDirectory)
    searchDirectories.add(goTools.map { it.asFile.path })
    hostPackages.set(hostCommands)
}

val goTest = tasks.register<GoExec>("goTest") {
    group = "verification"
    description = "Run the host tests of the Mac programs."
    dependsOn(generateGoProto)
    workingDir(layout.projectDirectory)
    environment("CGO_ENABLED", "0")
    args(listOf("test") + hostCommands)
}

/** 宿主 CLI 的发布矩阵：任务后缀、assets/host 目录、GOOS 与 GOARCH。 */
data class RoseTarget(
    val suffix: String,
    val platform: String,
    val goos: String,
    val goarch: String,
)

val roseTargets = listOf(
    RoseTarget("DarwinArm64", "darwin-arm64", "darwin", "arm64"),
    RoseTarget("LinuxAmd64", "linux-amd64", "linux", "amd64"),
    RoseTarget("WindowsAmd64", "windows-amd64", "windows", "amd64"),
)

// 每个 APK 都带全部发布产物，与构建机的操作系统和 CPU 架构无关。
val roseBuilds = roseTargets.associate { target ->
    target.platform to tasks.register<GoExec>("buildRose${target.suffix}") {
        group = "build"
        description = "Build rose for ${target.platform} into the APK host assets."
        dependsOn(generateGoProto)
        val binary = layout.buildDirectory.file("rose/${target.platform}/rose")
        outputs.file(binary)
        outputs.upToDateWhen { false }
        workingDir(layout.projectDirectory)
        environment("CGO_ENABLED", "0")
        environment("GOOS", target.goos)
        environment("GOARCH", target.goarch)
        args(
            "build",
            "-trimpath",
            "-buildvcs=auto",
            "-ldflags",
            "-s -w",
            "-o",
            binary.get().asFile,
            "./cmd/rose",
        )
    }
}

val stageHostAssets = tasks.register<GeneratedDirectory>("stageHostAssets") {
    group = "build"
    description = "Collect the rose binaries of the release matrix into assets/host."
    outputDirectory.set(layout.buildDirectory.dir("generated/hostAssets"))
    for (target in roseTargets) {
        from(roseBuilds.getValue(target.platform)) { into("host/${target.platform}") }
    }
}

// 开发宿主对应的发布平台；矩阵之外的宿主只让 ./gradlew device 失败，不影响 APK 构建。
val developmentPlatform = run {
    val os = System.getProperty("os.name")
    val arch = System.getProperty("os.arch")
    val arm = arch == "aarch64" || arch == "arm64"
    val intel = arch == "amd64" || arch == "x86_64"
    when {
        os.startsWith("Mac") && arm -> "darwin-arm64"
        os.startsWith("Linux") && intel -> "linux-amd64"
        os.startsWith("Windows") && intel -> "windows-amd64"
        else -> null
    }
}

// 开发用的 rose 就是本平台的发布产物，不另外编译同一程序。
val buildRose: TaskProvider<out Task> = developmentPlatform?.let { platform ->
    tasks.register<Sync>("buildRose") {
        group = "build"
        description = "Copy the rose of the development host to core/build/bin."
        dependsOn(roseBuilds.getValue(platform))
        from(layout.buildDirectory.file("rose/$platform/rose"))
        into(layout.buildDirectory.dir("bin"))
        rename { if (platform.startsWith("windows")) "rose.exe" else "rose" }
    }
} ?: tasks.register("buildRose") {
    group = "build"
    description = "Report that the development host is outside the release matrix."
    doLast {
        throw GradleException(
            "开发宿主 ${System.getProperty("os.name")}/${System.getProperty("os.arch")}" +
                " 不在发布矩阵内：darwin-arm64、linux-amd64、windows-amd64",
        )
    }
}

tasks.named("check") { dependsOn(goLint, goTest) }
// Both APK and Go embed consume the staged tree, including source-set additions.
android.sourceSets.getByName("main").assets.setSrcDirs(emptyList<File>())

androidComponents {
    onVariants { variant ->
        variant.sources.assets?.addGeneratedSourceDirectory(
            stageRuntimeAssets,
            RuntimeAssets::outputDirectory,
        )
        // 宿主产物是独立的资产树：不经过 stageRuntimeAssets，也不进入 mnt/files。
        variant.sources.assets?.addGeneratedSourceDirectory(
            stageHostAssets,
            GeneratedDirectory::outputDirectory,
        )
        variant.sources.manifests.addStaticManifestFile(
            "build/generated/manifest/ksp/AndroidManifest.xml",
        )
        val name = variant.name
        val cap = name.replaceFirstChar { it.uppercase() }
        val linkerFlags = buildList {
            if (variant.buildType == "release") addAll(listOf("-s", "-w"))
            add("-extldflags=-Wl,-z,max-page-size=16384")
            // dockerd reports the moby release it is built from, as upstream sets at build time.
            val dockerversion = "github.com/moby/moby/v2/dockerversion"
            val release = mobyGit("describe", "--tags", "--match", "docker-v*", "--abbrev=0")
            add("-X=$dockerversion.Version=${release.removePrefix("docker-v")}")
            add("-X=$dockerversion.GitCommit=${mobyGit("rev-parse", "--short=7", "HEAD")}")
            add("-X=$dockerversion.BuildTime=${mobyGit("log", "-1", "--format=%cI")}")
        }.joinToString(" ")
        val bind = tasks.register<GomobileBind>("bind${cap}Gomobile") {
            group = "build"
            description = "Build the $name Go AAR and Java sources."
            dependsOn(buildGomobile, generateGoProto, generateExecutionConstants, generateStateify)
            gomobile.set(buildGomobile.map { goTools.get().file("gomobile").asFile.path })
            searchDirectories.add(goTools.map { it.asFile.path })
            aarFile.set(layout.buildDirectory.file("gomobile/$name/core.aar"))
            sourcesJar.set(layout.buildDirectory.file("gomobile/$name/core-sources.jar"))
            workingDir(layout.projectDirectory)
            environment("CGO_LDFLAGS", "-llog -lm -ldl")
            environment("GOFLAGS", "-buildvcs=false")
            args(
                "bind",
                "-target", "android/arm64", "-androidapi",
                providers.gradleProperty(
                    "androidMinSdk",
                ).get(),
                // The excluded graphdrivers mount on the host, which an app cannot do.
                "-tags",
                listOf(
                    "rosetta_mobile_assets",
                    "exclude_graphdriver_btrfs",
                    "exclude_graphdriver_fuseoverlayfs",
                    "exclude_graphdriver_overlay2",
                    "exclude_graphdriver_zfs",
                ).joinToString(","),
                // gomobile 每次在新的临时目录里构建；去掉路径后同一源码得到同一个库。
                "-trimpath",
                "-javapkg", "com.github.rosetta.core.gobind",
                "-ldflags", linkerFlags,
                "-o", aarFile.get().asFile,
                "./bind", "./pkg/hosted/proxy", "./pkg/roles/sentry", "./pkg/engine",
            )
        }
        val sources = tasks.register<ExtractJavaSources>("explode${cap}GobindSources") {
            description = "Extract the $name gomobile Java sources."
            sourcesJar.set(bind.flatMap { it.sourcesJar })
            outputDirectory.set(layout.buildDirectory.dir("gobind/$name/src"))
        }
        variant.sources.java?.addGeneratedSourceDirectory(
            sources,
            ExtractJavaSources::outputDirectory,
        )

        val native = tasks.register<GeneratedDirectory>("extract${cap}GobindJni") {
            description = "Extract the $name gomobile JNI libraries."
            from(bind.flatMap { it.aarFile }.map { zipTree(it) }) {
                include("jni/**")
                eachFile { path = path.removePrefix("jni/") }
            }
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(
            native,
            GeneratedDirectory::outputDirectory,
        )
        val rules = tasks.register<Copy>("extract${cap}GobindRules") {
            description = "Extract the $name gomobile consumer ProGuard rules."
            from(bind.flatMap { it.aarFile }.map { zipTree(it) }) {
                include("proguard.txt")
            }
            into(layout.buildDirectory.dir("gobind/$name/rules"))
        }
        variant.consumerProguardFiles.add(
            rules.map { layout.buildDirectory.file("gobind/$name/rules/proguard.txt").get() },
        )
    }
}
