import java.util.zip.ZipFile

plugins {
    alias(libs.plugins.android.library)
}

// gomobile 每个应用只能有一个带 Go 运行时的库：所有导出的 Go 包在这里一次绑定成
// libgojni.so 和 com.github.rosetta.gobind 下的 Java 类。
android {
    namespace = "com.github.rosetta.gobind"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()
    ndkVersion = providers.gradleProperty("ndkVersion").get()

    defaultConfig {
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        ndk { abiFilters += "arm64-v8a" }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

val goBin = rootProject.extra["goBin"] as String
val goToolsDirectory = layout.buildDirectory.dir("go-tools")
val goPath = goToolsDirectory.get().asFile.absolutePath + File.pathSeparator +
    (rootProject.extra["toolPath"] as String)

val goSources = fileTree(layout.projectDirectory) {
    include("**/*.go")
    exclude("build/**")
}
tasks.register<Exec>("goFormat") {
    group = "formatting"
    description = "Format the Go sources of the binding module."
    executable(File(File(goBin).parentFile, "gofmt"))
    argumentProviders.add { listOf("-w") + goSources.files.map { it.absolutePath }.sorted() }
}
val androidClang = androidComponents.sdkComponents.ndkDirectory.map { ndk ->
    ndk.asFileTree.matching {
        include("toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang")
    }
        .singleFile
}
tasks.register<Exec>("goLint") {
    group = "verification"
    description = "Run golangci-lint on the binding module for Android arm64."
    dependsOn(":core:buildGoTools", ":core:generateGoSources")
    workingDir(layout.projectDirectory)
    environment("GOOS", "android")
    environment("GOARCH", "arm64")
    environment("CGO_ENABLED", "1")
    environment("GOFLAGS", "-buildvcs=false")
    environment("PATH", goPath)
    doFirst { environment("CC", androidClang.get().absolutePath) }
    commandLine(
        project(":core").layout.buildDirectory.file("go-tools/golangci-lint").get().asFile,
        "run",
        "--config",
        rootProject.file(".golangci.yml"),
        "./...",
    )
}

// gomobile/gobind 与本模块依赖的 x/mobile 同版本；go build 自己判断是否过期。
val buildGomobile = tasks.register<Exec>("buildGomobile") {
    group = "build"
    description = "Build the gomobile and gobind tools pinned by the binding module."
    outputs.upToDateWhen { false }
    workingDir(layout.projectDirectory)
    environment("GOFLAGS", "-buildvcs=false")
    environment("PATH", rootProject.extra["toolPath"] as String)
    commandLine(
        goBin,
        "build",
        "-o",
        goToolsDirectory.get().asFile.absolutePath + File.separator,
        "golang.org/x/mobile/cmd/gomobile",
        "golang.org/x/mobile/cmd/gobind",
    )
}

androidComponents {
    onVariants { variant ->
        val name = variant.name
        val cap = name.replaceFirstChar { it.uppercase() }
        val linkerFlags = buildList {
            if (variant.buildType == "release") addAll(listOf("-s", "-w"))
            add("-extldflags=-Wl,-z,max-page-size=16384")
        }.joinToString(" ")
        val bind = tasks.register<GomobileBind>("bind${cap}Gomobile") {
            group = "build"
            description = "Build the $name Go AAR and Java sources."
            dependsOn(buildGomobile, ":core:generateGoSources")
            // Let Go check package dependencies and reuse its build cache.
            outputs.upToDateWhen { false }
            aarFile.set(layout.buildDirectory.file("gomobile/$name/gobind.aar"))
            sourcesJar.set(layout.buildDirectory.file("gomobile/$name/gobind-sources.jar"))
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
                "-tags", "rosetta_mobile_assets",
                "-javapkg", "com.github.rosetta.gobind",
                "-ldflags", linkerFlags,
                "-o", aarFile.get().asFile,
                "./bind",
                "github.com/LukeXeon/rosetta/core/pkg/hosted/proxy",
                "github.com/LukeXeon/rosetta/core/pkg/roles/sentry",
                "github.com/LukeXeon/rosetta/engine",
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
