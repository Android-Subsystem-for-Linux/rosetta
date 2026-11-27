import groovy.json.JsonOutput
import java.io.ByteArrayOutputStream
import java.security.MessageDigest
import java.util.zip.ZipFile
import javax.inject.Inject
import org.apache.commons.compress.archivers.ar.ArArchiveInputStream
import org.apache.commons.compress.archivers.tar.TarArchiveInputStream
import org.gradle.process.ExecOperations
import org.tukaani.xz.XZInputStream

buildscript {
    repositories { mavenCentral() }
    dependencies {
        classpath(libs.commons.compress)
        classpath(libs.xz)
    }
}

plugins {
    alias(libs.plugins.android.library)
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
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    ndkVersion = providers.gradleProperty("ndkVersion").get()

    defaultConfig {
        /* 原生构建和运行均从 API 26 起支持。 */
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        ndk { abiFilters += "arm64-v8a" }
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        consumerProguardFiles("consumer-rules.pro")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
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

dependencies {
    api(project(":proto")) // AIDL exposes generated types as Envelope arguments.
    implementation(project(":shim")) // executor 角色的 rust cdylib 与 uniffi 绑定
    implementation(project(":annotations")) // @RosettaProcess 注解(独立模块)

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

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

val repository = rootProject.layout.projectDirectory

/** Runs git in the moby submodule and returns its trimmed output. */
fun mobyGit(vararg arguments: String): String = providers.exec {
    commandLine("git", "-C", repository.dir("third_party/moby").asFile.path, *arguments)
}.standardOutput.asText.get().trim()

val goBin = rootProject.extra["goBin"] as String
val cargoBin = rootProject.extra["cargoBin"] as String
val cmakeBin = rootProject.extra["cmakeBin"] as String
val goToolsDirectory = layout.buildDirectory.dir("go-tools")
val goPath = goToolsDirectory.get().asFile.absolutePath + File.pathSeparator +
    (rootProject.extra["toolPath"] as String)
val androidClang = androidComponents.sdkComponents.ndkDirectory.map { ndk ->
    ndk.asFileTree.matching {
        include("toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang")
    }
        .singleFile
}

// gomobile/gobind 必须与 core 依赖的 x/mobile 同版本；其余工具在独立的 tools/ 模块中固定版本，
// 不进入产品模块的依赖图。
val buildGoTools = tasks.register<BuildGoTools>("buildGoTools") {
    group = "build"
    description = "Build the pinned gomobile, Protobuf generator and golangci-lint tools."
    modules.put(
        layout.projectDirectory.asFile.absolutePath,
        "golang.org/x/mobile/cmd/gomobile golang.org/x/mobile/cmd/gobind",
    )
    modules.put(
        repository.dir("tools/protogen").asFile.absolutePath,
        "github.com/bufbuild/buf/cmd/buf google.golang.org/protobuf/cmd/protoc-gen-go " +
            "google.golang.org/grpc/cmd/protoc-gen-go-grpc",
    )
    modules.put(
        repository.dir("tools/golangci").asFile.absolutePath,
        "github.com/golangci/golangci-lint/v2/cmd/golangci-lint",
    )
    outputDirectory.set(goToolsDirectory)
    goCommand.set(goBin)
    searchPath.set(goPath)
}

val generateGoProto = tasks.register<Exec>("generateGoProto") {
    group = "build"
    description = "Generate the Go protobuf and gRPC sources under core/api."
    dependsOn(buildGoTools)
    inputs.dir(repository.dir("proto/src/main/proto"))
    inputs.file("buf.gen.yaml")
    outputs.dir("api")
    workingDir(layout.projectDirectory)
    environment("PATH", goPath)
    executable(goToolsDirectory.get().file("buf").asFile)
    args("generate", "--template", "buf.gen.yaml")
}

val generateExecutionConstants = tasks.register<Exec>("generateExecutionConstants") {
    group = "build"
    description = "Generate the /dev/shim Go constants from shim/abi/src/lib.rs."
    val output = file("pkg/sentry/extensions/shim/abi_generated.go")
    inputs.file(repository.file("shim/abi/src/lib.rs"))
    inputs.dir(repository.dir("shim/tools/xta64-bindings/src"))
    outputs.file(output)
    environment("PATH", rootProject.extra["toolPath"] as String)
    commandLine(
        cargoBin, "run", "--quiet", "--locked",
        "--manifest-path", repository.file("shim/tools/xta64-bindings/Cargo.toml").asFile,
        "--", "go", output,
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
val generateStateify = tasks.register<Exec>("generateStateify") {
    group = "build"
    description = "Generate save/restore code for the out-of-tree Sentry packages."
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
    environment("PATH", goPath)
    commandLine(
        listOf(goBin, "run", "-C", repository.dir("tools/stateify").asFile.absolutePath, ".") +
            statefulPackages,
    )
}

// Box64 compatibility layer built from the submodule plus the Debian arm64 glibc closure it
// loads with. The APK reads it through the assets API, standalone programs embed the same tree.
val xta64Runtime = configurations.register("xta64Runtime") {
    isCanBeConsumed = false
    isTransitive = false
}
dependencies {
    xta64Runtime("debian:glibc:2.44-2") {
        artifact {
            name = "libc6"
            extension = "deb"
        }
    }
    xta64Runtime("debian:gcc-16:16.2.0-3") {
        artifact {
            name = "libgcc-s1"
            extension = "deb"
        }
        artifact {
            name = "gcc-16-base"
            extension = "deb"
        }
    }
}
val xta64PackageSha256 = mapOf(
    "libc6-2.44-2.deb" to "e00a9157ce5b3dce34f1b907d013245b55849c3d0918db7ec6002d4f06fb4bba",
    "libgcc-s1-16.2.0-3.deb" to "0b64848c56954c919709a045dc77972d5787922e3585795bfe2fcb1009647bad",
    "gcc-16-base-16.2.0-3.deb" to
        "c9c21cce3ac88d1e8bcf1b990c9589cb6ed7cf4cfb84d6eb7efd35a79896251a",
)
val glibcLibraries = listOf(
    "ld-linux-aarch64.so.1", "libc.so.6", "libdl.so.2", "libm.so.6", "libmvec.so.1",
    "libnss_dns.so.2", "libnss_files.so.2", "libpthread.so.0", "libresolv.so.2",
    "librt.so.1", "libutil.so.1",
)
val xta64PackageMembers = buildMap {
    val multiarch = "usr/lib/aarch64-linux-gnu"
    for (library in glibcLibraries) put("libc6-2.44-2.deb!$multiarch/$library", "lib/$library")
    put("libc6-2.44-2.deb!usr/share/doc/libc6/copyright", "licenses/libc6")
    put("libgcc-s1-16.2.0-3.deb!$multiarch/libgcc_s.so.1", "lib/libgcc_s.so.1")
    put("gcc-16-base-16.2.0-3.deb!usr/share/doc/gcc-16-base/copyright", "licenses/libgcc")
}
val buildXta64Payload = tasks.register<Xta64Payload>("buildXta64Payload") {
    group = "build"
    description =
        "Build the xta64 loader and assemble its runtime libraries."
    packages.from(xta64Runtime)
    sha256.putAll(xta64PackageSha256)
    members.putAll(xta64PackageMembers)
    box64.set(repository.dir("third_party/box64"))
    loaderSources.from(
        repository.dir("third_party/box64").asFileTree.matching { exclude(".git") },
        repository.dir("xta64").asFileTree.matching { exclude("build/**") },
        repository.dir("shim/abi").asFileTree,
        repository.files("Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml"),
    )
    cargoCommand.set(cargoBin)
    workspace.set(repository)
    searchPath.set(rootProject.extra["toolPath"] as String)
    outputDirectory.set(layout.buildDirectory.dir("generated/xta64Assets"))
}

val buildDockerInit = tasks.register<DockerInitPayload>("buildDockerInit") {
    group = "build"
    description = "Build the static tini binary packaged as docker-init."
    tini.set(repository.dir("third_party/tini"))
    tiniSources.from(
        repository.dir("third_party/tini").asFileTree.matching { exclude(".git") },
    )
    revision.set(
        providers.exec {
            commandLine(
                "git",
                "-C",
                repository.dir("third_party/tini").asFile.path,
                "rev-parse",
                "HEAD",
            )
        }.standardOutput.asText.map { it.trim() },
    )
    toolchain.set(layout.projectDirectory.file("cmake/docker-init.cmake"))
    cmakeCommand.set(cmakeBin)
    searchPath.set(rootProject.extra["toolPath"] as String)
    buildDirectory.set(layout.buildDirectory.dir("docker-init"))
    outputDirectory.set(layout.buildDirectory.dir("generated/dockerInitAssets"))
}

val stageRuntimeAssets = tasks.register<RuntimeAssets>("stageRuntimeAssets") {
    sourceAssets.set(layout.projectDirectory.dir("src/main/assets"))
    generated.from(
        buildXta64Payload.flatMap { it.outputDirectory },
        buildDockerInit.flatMap { it.outputDirectory },
    )
    outputDirectory.set(layout.projectDirectory.dir("assets/files"))
}

val generateGoSources = tasks.register("generateGoSources") {
    group = "build"
    description = "Generate every Go source and embedded resource that core compiles against."
    dependsOn(generateGoProto, generateExecutionConstants, generateStateify, stageRuntimeAssets)
}
generateStateify.configure { mustRunAfter(generateGoProto, generateExecutionConstants) }

val goSources = fileTree(layout.projectDirectory) {
    include("**/*.go")
    exclude("build/**", "api/**", "**/.tools/**", "**/*_autogen*.go", "**/*_generated.go")
}
tasks.register<Exec>("goFormat") {
    group = "formatting"
    description = "Format handwritten Go sources."
    executable(File(File(goBin).parentFile, "gofmt"))
    argumentProviders.add { listOf("-w") + goSources.files.map { it.absolutePath }.sorted() }
}

// The Mac programs: runsc and pier, the Docker API tunnel.
val hostCommands = listOf("./cmd/runsc", "./cmd/pier", "./cmd/internal/...")

val goLint = tasks.register<GoLint>("goLint") {
    group = "verification"
    description = "Check Go formatting and run golangci-lint for Android arm64 and the Mac."
    dependsOn(buildGoTools, generateGoSources)
    sources.from(goSources)
    golangci.set(goToolsDirectory.map { it.file("golangci-lint") })
    config.set(repository.file(".golangci.yml"))
    goCommand.set(goBin)
    searchPath.set(goPath)
    compiler.set(androidClang.map { it.absolutePath })
    moduleDirectory.set(layout.projectDirectory)
    hostPackages.set(hostCommands)
}

val goTest = tasks.register<Exec>("goTest") {
    group = "verification"
    description = "Run the host tests of the Mac programs."
    dependsOn(generateGoProto)
    workingDir(layout.projectDirectory)
    environment("PATH", goPath)
    environment("CGO_ENABLED", "0")
    commandLine(listOf(goBin, "test") + hostCommands)
}

for ((task, program) in listOf("buildRunsc" to "runsc", "buildPier" to "pier")) {
    tasks.register<Exec>(task) {
        group = "build"
        description = "Build $program for the development host."
        dependsOn(generateGoProto)
        val output = layout.buildDirectory.file("bin/$program")
        outputs.file(output)
        outputs.upToDateWhen { false }
        workingDir(layout.projectDirectory)
        environment("PATH", goPath)
        environment("CGO_ENABLED", "0")
        commandLine(goBin, "build", "-buildvcs=auto", "-o", output.get().asFile, "./cmd/$program")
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
        // A process has one Go runtime, so every exported Go package goes into this one binding.
        val bind = tasks.register<GomobileBind>("bind${cap}Gomobile") {
            group = "build"
            description = "Build the $name Go AAR and Java sources."
            dependsOn(buildGoTools, generateGoProto, generateExecutionConstants, generateStateify)
            // Let Go check package dependencies and reuse its build cache.
            outputs.upToDateWhen { false }
            aarFile.set(layout.buildDirectory.file("gomobile/$name/core.aar"))
            sourcesJar.set(layout.buildDirectory.file("gomobile/$name/core-sources.jar"))
            workingDir(layout.projectDirectory)
            // gomobile 生成 Android 绑定时沿用调用环境的 GOARCH。
            environment("GOARCH", "arm64")
            environment("CGO_ENABLED", "1")
            environment("CGO_LDFLAGS", "-llog -lm -ldl")
            environment("GOFLAGS", "-buildvcs=false")
            environment(
                "ANDROID_NDK_HOME",
                androidComponents.sdkComponents.ndkDirectory.get().asFile,
            )
            environment("PATH", goPath)
            commandLine(
                goToolsDirectory.get().file("gomobile").asFile,
                "bind",
                "-target", "android/arm64", "-androidapi", "26",
                // The excluded graphdrivers mount on the host, which an app cannot do.
                "-tags",
                listOf(
                    "rosetta_mobile_assets",
                    "exclude_graphdriver_btrfs",
                    "exclude_graphdriver_fuseoverlayfs",
                    "exclude_graphdriver_overlay2",
                    "exclude_graphdriver_zfs",
                ).joinToString(","),
                "-javapkg", "com.github.rosetta.core.gobind",
                "-ldflags", linkerFlags,
                "-o", aarFile.get().asFile,
                "./bind", "./pkg/hosted/proxy", "./pkg/roles/sentry", "./pkg/engine",
            )
        }
        val sources = tasks.register("explode${cap}GobindSources", ExplodeGobindSources::class) {
            description = "Extract the $name gomobile Java sources."
            sourcesJar.set(bind.flatMap { it.sourcesJar })
            outputDir.set(layout.buildDirectory.dir("gobind/$name/src"))
        }
        variant.sources.java?.addGeneratedSourceDirectory(sources) { it.outputDir }

        val native = tasks.register<ExtractGobindJni>("extract${cap}GobindJni") {
            description = "Extract the $name gomobile JNI libraries."
            from(bind.flatMap { it.aarFile }.map { zipTree(it) }) {
                include("jni/**")
                eachFile { path = path.removePrefix("jni/") }
            }
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(native) { it.outputDir }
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

abstract class BuildGoTools : DefaultTask() {
    /** Module directory to the space-separated packages built from it. */
    @get:Input abstract val modules: MapProperty<String, String>

    @get:Internal abstract val goCommand: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val execOperations: ExecOperations

    init {
        // go build 自己判断工具是否过期，并复用 Go 构建缓存。
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun build() {
        val output = outputDirectory.get().asFile.absolutePath + File.separator
        for ((module, packages) in modules.get()) {
            execOperations.exec {
                workingDir(module)
                environment("GOFLAGS", "-buildvcs=false")
                environment("PATH", searchPath.get())
                commandLine(listOf(goCommand.get(), "build", "-o", output) + packages.split(" "))
            }
        }
    }
}

abstract class GoLint : DefaultTask() {
    @get:InputFiles abstract val sources: ConfigurableFileCollection

    @get:InputFile abstract val golangci: RegularFileProperty

    @get:InputFile abstract val config: RegularFileProperty

    @get:Internal abstract val goCommand: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:Internal abstract val compiler: Property<String>

    @get:Internal abstract val moduleDirectory: DirectoryProperty

    @get:Input abstract val hostPackages: ListProperty<String>

    @get:Inject abstract val execOperations: ExecOperations

    init {
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun lint() {
        val gofmt = File(File(goCommand.get()).parentFile, "gofmt").absolutePath
        val unformatted = ByteArrayOutputStream()
        execOperations.exec {
            commandLine(listOf(gofmt, "-l") + sources.files.map { it.absolutePath }.sorted())
            standardOutput = unformatted
        }
        if (unformatted.size() > 0) throw GradleException("gofmt 未格式化:\n$unformatted")
        val run =
            listOf(
                golangci.get().asFile.absolutePath,
                "run",
                "--config",
                config.get().asFile.absolutePath,
            )
        val android = mapOf(
            "GOOS" to "android",
            "GOARCH" to "arm64",
            "CGO_ENABLED" to "1",
            "CC" to compiler.get(),
        )
        lint(android, run + "./...")
        lint(android, run + listOf("--build-tags", "rosetta_mobile_assets", "./..."))
        // The Mac programs run on the development host; lint them for it as well.
        lint(mapOf("CGO_ENABLED" to "0"), run + hostPackages.get())
    }

    private fun lint(target: Map<String, String>, command: List<String>) {
        execOperations.exec {
            workingDir(moduleDirectory)
            environment("PATH", searchPath.get())
            environment("GOFLAGS", "-buildvcs=false")
            environment(target)
            commandLine(command)
        }
    }
}

abstract class Xta64Payload : DefaultTask() {
    @get:InputFiles abstract val packages: ConfigurableFileCollection

    /** Package file name to its pinned SHA-256. */
    @get:Input abstract val sha256: MapProperty<String, String>

    /** `<package file>!<path in data.tar>` to the path under xta64/. */
    @get:Input abstract val members: MapProperty<String, String>

    @get:InputFiles abstract val loaderSources: ConfigurableFileCollection

    @get:Internal abstract val box64: DirectoryProperty

    @get:Internal abstract val workspace: DirectoryProperty

    @get:Internal abstract val cargoCommand: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction
    fun assemble() {
        val root = outputDirectory.get().asFile
        root.deleteRecursively()
        val payload = File(root, "xta64")
        execOperations.exec {
            environment("PATH", searchPath.get())
            commandLine(
                cargoCommand.get(), "run", "--quiet", "--locked",
                "--manifest-path",
                workspace.get().file(
                    "xta64/tools/xta64-build/Cargo.toml",
                ).asFile,
                "--", "loader", payload, "--strip",
            )
        }
        for (deb in packages.files) extract(deb, payload)
        box64.get().file("system/box64.box64rc").asFile.copyTo(File(payload, "lib/box64rc"))
        box64.get().file("LICENSE").asFile.copyTo(File(payload, "licenses/box64"))
        val manifest = payload.walkTopDown().filter { it.isFile }
            .map { it.relativeTo(payload).invariantSeparatorsPath }.sorted()
            .joinToString("") { "${digest(File(payload, it))}  $it\n" }
        File(payload, "SHA256SUMS").writeText(manifest)
    }

    private fun extract(deb: File, payload: File) {
        val expected =
            sha256.get()[deb.name] ?: throw GradleException("未固定 SHA-256 的包: ${deb.name}")
        if (digest(deb) != expected) throw GradleException("${deb.name} 的 SHA-256 不是 $expected")
        val wanted = members.get().filterKeys { it.startsWith("${deb.name}!") }
            .mapKeys { it.key.substringAfter('!') }.toMutableMap()
        ArArchiveInputStream(deb.inputStream().buffered()).use { ar ->
            while (true) {
                val entry = ar.nextEntry ?: break
                if (entry.name != "data.tar.xz") continue
                val tar = TarArchiveInputStream(XZInputStream(ar))
                while (true) {
                    val file = tar.nextEntry ?: break
                    val target = wanted.remove(file.name.removePrefix("./")) ?: continue
                    if (!file.isFile) throw GradleException("${deb.name}: ${file.name} 不是普通文件")
                    val output = File(payload, target).apply { parentFile.mkdirs() }
                    output.outputStream().use { tar.copyTo(it) }
                    // The guest runtime publishes its loader and libraries executable.
                    output.setExecutable(
                        target.startsWith("lib/") || file.mode and 0b001_001_001 != 0,
                        false,
                    )
                }
            }
        }
        if (wanted.isNotEmpty()) throw GradleException("${deb.name} 缺少 ${wanted.keys}")
    }

    private fun digest(file: File): String =
        MessageDigest.getInstance("SHA-256").digest(file.readBytes()).joinToString("") {
            "%02x".format(it)
        }
}

abstract class DockerInitPayload : DefaultTask() {
    @get:Internal abstract val tini: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val tiniSources: ConfigurableFileCollection

    @get:Input abstract val revision: Property<String>

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val toolchain: RegularFileProperty

    @get:Internal abstract val cmakeCommand: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:Internal abstract val buildDirectory: DirectoryProperty

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction
    fun assemble() {
        val source = tini.get().asFile
        val build = buildDirectory.get().asFile
        build.deleteRecursively()
        execOperations.exec {
            environment("PATH", searchPath.get())
            commandLine(
                cmakeCommand.get(),
                "-S", source,
                "-B", build,
                "-G", "Ninja",
                "-DCMAKE_TOOLCHAIN_FILE=${toolchain.get().asFile.absolutePath}",
                "-DCMAKE_BUILD_TYPE=Release",
                "-Wno-dev",
                "-Wno-deprecated",
            )
        }
        execOperations.exec {
            environment("PATH", searchPath.get())
            commandLine(cmakeCommand.get(), "--build", build, "--target", "tini-static")
        }
        val root = outputDirectory.get().asFile
        root.deleteRecursively()
        val binary = File(root, "docker/docker-init").apply { parentFile.mkdirs() }
        File(build, "tini-static").copyTo(binary)
        binary.setExecutable(true, false)
        File(source, "LICENSE").copyTo(
            File(root, "docker/licenses/tini").apply { parentFile.mkdirs() },
        )
    }
}

abstract class RuntimeAssets : DefaultTask() {
    @get:Internal abstract val sourceAssets: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    val sourceFiles: FileTree get() = sourceAssets.asFileTree

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val generated: ConfigurableFileCollection

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val fileOperations: FileSystemOperations

    // Gradle's file-content snapshots do not include changes to the execute bit.
    @get:Input
    val executableFiles: List<String>
        get() = (listOf(sourceAssets.dir("uncompressed").get().asFile) + generated.files)
            .flatMap { root ->
                root.walkTopDown().filter { it.isFile && it.canExecute() }
                    .map { it.relativeTo(root).invariantSeparatorsPath }.toList()
            }.sorted()

    @TaskAction
    fun stage() {
        val output = outputDirectory.get().asFile
        fileOperations.sync {
            from(sourceAssets)
            for (dir in generated.files) {
                from(dir) { into("uncompressed") }
            }
            into(output)
            duplicatesStrategy = DuplicatesStrategy.FAIL
        }
        output.resolve("uncompressed.exec.json").writeText(JsonOutput.toJson(executableFiles))
    }
}

abstract class GomobileBind : Exec() {
    @get:OutputFile abstract val aarFile: RegularFileProperty

    @get:OutputFile abstract val sourcesJar: RegularFileProperty
}

abstract class ExtractGobindJni : Sync() {
    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    init {
        into(outputDir)
    }
}

abstract class ExplodeGobindSources : DefaultTask() {
    @get:InputFile abstract val sourcesJar: RegularFileProperty

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun extract() {
        val root = outputDir.get().asFile
        root.deleteRecursively()
        ZipFile(sourcesJar.get().asFile).use { archive ->
            val entries = archive.entries()
            while (entries.hasMoreElements()) {
                val item = entries.nextElement()
                if (item.isDirectory || !item.name.endsWith(".java")) continue
                val output = File(root, item.name)
                output.parentFile.mkdirs()
                archive.getInputStream(item).use { it.copyTo(output.outputStream()) }
            }
        }
    }
}
