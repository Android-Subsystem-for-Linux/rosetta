import java.util.zip.ZipFile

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
        externalNativeBuild { cmake { targets += "rosetta_aar" } }
    }
    buildTypes.configureEach {
        externalNativeBuild.cmake.arguments.add(
            "-DROSETTA_AAR_DIR=${layout.buildDirectory.dir("aar/$name").get().asFile.absolutePath}",
        )
    }
    externalNativeBuild { cmake { path = file("CMakeLists.txt") } }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

androidComponents {
    onVariants { variant ->
        variant.sources.assets?.addStaticSourceDirectory("assets/files")
        val name = variant.name
        val cap = name.replaceFirstChar { it.uppercase() }
        val sources = tasks.register("explode${cap}GobindSources", ExplodeGobindSources::class) {
            dependsOn("externalNativeBuild$cap")
            sourcesJar.set(layout.buildDirectory.file("aar/${variant.buildType}/core-sources.jar"))
            outputDir.set(layout.buildDirectory.dir("gobind/$name/src"))
        }
        variant.sources.java?.addGeneratedSourceDirectory(sources) { it.outputDir }

        val native = tasks.register("extract${cap}GobindJni", Copy::class) {
            dependsOn("externalNativeBuild$cap")
            from(zipTree(layout.buildDirectory.file("aar/${variant.buildType}/core.aar"))) {
                include("jni/**")
                eachFile { path = path.removePrefix("jni/") }
            }
            into(layout.buildDirectory.dir("gobind/$name/jni"))
        }
        val rules = tasks.register<Copy>("extract${cap}GobindRules") {
            dependsOn("externalNativeBuild$cap")
            from(zipTree(layout.buildDirectory.file("aar/${variant.buildType}/core.aar"))) {
                include("proguard.txt")
            }
            into(layout.buildDirectory.dir("gobind/$name/rules"))
        }
        variant.consumerProguardFiles.add(
            rules.map { layout.buildDirectory.file("gobind/$name/rules/proguard.txt").get() },
        )
        variant.sources.jniLibs?.addStaticSourceDirectory("build/gobind/$name/jni")
        tasks.matching { it.name == "merge${cap}JniLibFolders" }
            .configureEach { dependsOn(native) }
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
