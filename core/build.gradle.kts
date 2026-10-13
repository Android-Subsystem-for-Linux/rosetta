import java.util.zip.ZipFile
import javax.inject.Inject
import org.gradle.api.file.FileSystemOperations
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.library)
}

android {
    lint {
        abortOnError = true
        warningsAsErrors = true
        checkTestSources = true
        // The approved native architecture is arm64 only; x86_64 requires user authorization.
        disable += "ChromeOsAbiSupport"
        // Report upgrade suggestions without treating dependency age as a code defect.
        informational +=
            setOf(
                "GradleDependency",
                "NewerVersionAvailable",
                "AndroidGradlePluginVersion",
                "OldTargetApi",
            )
    }
    namespace = "com.github.rosetta.core"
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

val goToolsDirectory = layout.buildDirectory.dir("go-tools")
val protoTemplate = rootProject.layout.projectDirectory.file("buf.gen.yaml")
val goPath = goToolsDirectory.zip(providers.environmentVariable("PATH")) { directory, path ->
    "${directory.asFile}${File.pathSeparator}$path"
}
// gomobile/gobind 必须与 core 依赖的 x/mobile 同版本；Protobuf 生成器在独立的
// tools/protogen 模块中固定版本，不进入产品模块的依赖图。
val buildGoTools = tasks.register<BuildGoTools>("buildGoTools") {
    group = "build"
    description = "Build the pinned gomobile and Protobuf generator tools."
    productModule.set(layout.projectDirectory)
    generatorModule.set(rootProject.layout.projectDirectory.dir("tools/protogen"))
    outputDirectory.set(goToolsDirectory)
}
val generateGoProto = tasks.register<Exec>("generateGoProto") {
    group = "build"
    description = "Generate the shared Go protobuf and gRPC sources."
    dependsOn(buildGoTools)
    workingDir(rootProject.layout.projectDirectory)
    doFirst {
        environment("PATH", goPath.get())
        commandLine(
            goToolsDirectory.get().file("buf").asFile,
            "generate",
            "proto",
            "--template",
            protoTemplate.asFile,
        )
    }
}
val ndkDirectory = androidComponents.sdkComponents.ndkDirectory
val box64Source = rootProject.layout.projectDirectory.dir("third_party/box64")
val runtimeBuildDirectory = layout.projectDirectory.dir("pkg/sentry/extensions/systemruntime")
val buildRuntimeAssets = tasks.register<BuildRuntimeAssets>("buildRuntimeAssets") {
    group = "build"
    description = "Build official Box64 and assemble the APK runtime assets."
    resourcesDirectory.set(layout.projectDirectory.dir("assets/files"))
    sourceDirectory.set(box64Source)
    buildScript.set(runtimeBuildDirectory.file("build_box64.sh"))
    inputs.file(runtimeBuildDirectory.file("Dockerfile"))
    inputs.property(
        "box64Revision",
        providers.exec {
            workingDir(box64Source)
            commandLine("git", "rev-parse", "HEAD")
        }.standardOutput.asText.map { it.trim() },
    )
    workDirectory.set(layout.buildDirectory.dir("box64"))
    outputDirectory.set(layout.buildDirectory.dir("generated/runtime-assets"))
}

androidComponents {
    onVariants { variant ->
        variant.sources.assets?.addGeneratedSourceDirectory(
            buildRuntimeAssets,
            BuildRuntimeAssets::outputDirectory,
        )
        val name = variant.name
        val cap = name.replaceFirstChar { it.uppercase() }
        val linkerFlags = buildList {
            if (variant.buildType == "release") addAll(listOf("-s", "-w"))
            add("-extldflags=-Wl,-z,max-page-size=16384")
        }.joinToString(" ")
        val bind = tasks.register<GomobileBind>("bind${cap}Gomobile") {
            group = "build"
            description = "Build the $name Go AAR and Java sources."
            dependsOn(generateGoProto)
            // Let Go check package dependencies and reuse its build cache.
            outputs.upToDateWhen { false }
            aarFile.set(layout.buildDirectory.file("gomobile/$name/core.aar"))
            sourcesJar.set(layout.buildDirectory.file("gomobile/$name/core-sources.jar"))
            workingDir(layout.projectDirectory)
            environment("CGO_ENABLED", "1")
            environment("CGO_LDFLAGS", "-llog -lm -ldl")
            environment("GOFLAGS", "-buildvcs=false")
            doFirst {
                aarFile.get().asFile.parentFile.mkdirs()
                environment("ANDROID_NDK_HOME", ndkDirectory.get().asFile)
                environment("PATH", goPath.get())
                commandLine(
                    goToolsDirectory.get().file("gomobile").asFile,
                    "bind",
                    "-target", "android/arm64", "-androidapi", "26",
                    "-tags", "rosetta_mobile_assets",
                    "-javapkg", "com.github.rosetta.gobind",
                    "-ldflags", linkerFlags,
                    "-o", aarFile.get().asFile,
                    "./bind", "./pkg/hosted/proxy", "./pkg/roles/sentry", "./pkg/roles/gofer",
                )
            }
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

abstract class BuildRuntimeAssets : DefaultTask() {
    @get:InputDirectory abstract val resourcesDirectory: DirectoryProperty

    @get:InputDirectory abstract val sourceDirectory: DirectoryProperty

    @get:InputFile abstract val buildScript: RegularFileProperty

    @get:LocalState abstract val workDirectory: DirectoryProperty

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val files: FileSystemOperations

    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction
    fun build() {
        files.sync {
            from(resourcesDirectory)
            into(outputDirectory)
        }
        execOperations.exec {
            commandLine(
                "bash",
                buildScript.get().asFile,
                sourceDirectory.get().asFile,
                workDirectory.get().asFile,
                outputDirectory.get().dir("x64loader").asFile,
            )
        }
    }
}

abstract class BuildGoTools : DefaultTask() {
    @get:Internal abstract val productModule: DirectoryProperty

    @get:Internal abstract val generatorModule: DirectoryProperty

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val execOperations: ExecOperations

    init {
        // go build 自己判断工具是否过期，并复用 Go 构建缓存。
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun build() {
        val output = outputDirectory.get().asFile.absolutePath + File.separator
        val tools = mapOf(
            productModule.get() to listOf(
                "golang.org/x/mobile/cmd/gomobile",
                "golang.org/x/mobile/cmd/gobind",
            ),
            generatorModule.get() to listOf(
                "github.com/bufbuild/buf/cmd/buf",
                "google.golang.org/protobuf/cmd/protoc-gen-go",
                "google.golang.org/grpc/cmd/protoc-gen-go-grpc",
            ),
        )
        for ((module, packages) in tools) {
            execOperations.exec {
                workingDir(module.asFile)
                environment("GOFLAGS", "-buildvcs=false")
                commandLine(listOf("go", "build", "-o", output) + packages)
            }
        }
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
