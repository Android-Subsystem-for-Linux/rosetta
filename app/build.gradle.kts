import com.android.build.api.artifact.SingleArtifact
import groovy.json.JsonOutput
import java.awt.RenderingHints
import java.awt.image.BufferedImage
import java.io.BufferedOutputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.DigestOutputStream
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.util.Base64
import java.util.zip.GZIPOutputStream
import javax.imageio.ImageIO
import javax.inject.Inject
import org.apache.commons.compress.archivers.tar.TarArchiveEntry
import org.apache.commons.compress.archivers.tar.TarArchiveOutputStream
import org.gradle.process.ExecOperations

buildscript {
    repositories { mavenCentral() }
    dependencies {
        classpath(libs.commons.compress)
    }
}

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.serialization)
}

android {
    ndkVersion = providers.gradleProperty("ndkVersion").get()
    namespace = "com.github.rosetta.app"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        ndk { abiFilters += "arm64-v8a" }
        targetSdk = providers.gradleProperty("androidTargetSdk").get().toInt()
        versionCode = 1
        versionName = "1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    // 每个 Worker 都是独立的 AMS 进程。dex 以不压缩、页对齐方式打包,ART
    // 直接映射 APK 内的 dex,每次进程出生不再解压数十 MB 的类文件。
    packaging {
        dex { useLegacyPackaging = false }
    }
}

val repository = rootProject.layout.projectDirectory
val arcaneDirectory = repository.dir("third_party/arcane")

fun arcaneGit(vararg arguments: String): String = providers.exec {
    commandLine("git", "-C", arcaneDirectory.asFile.path, *arguments)
}.standardOutput.asText.get().trim()

val buildArcaneImage = tasks.register<BuildArcaneImage>("buildArcaneImage") {
    group = "build"
    description = "Build Arcane frontend + arm64 Go backend and package it as an OCI image tar."
    arcaneDir.set(arcaneDirectory)
    arcaneSources.from(
        arcaneDirectory.dir("frontend").asFileTree.matching {
            exclude("node_modules/**", ".svelte-kit/**", "build/**")
        },
        arcaneDirectory.dir("backend").asFileTree.matching {
            exclude("frontend/dist/**")
        },
        arcaneDirectory.files("package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"),
    )
    revision.set(providers.provider { arcaneGit("rev-parse", "--short=12", "HEAD") })
    commitTime.set(providers.provider { arcaneGit("log", "-1", "--format=%cI") })
    goCommand.set(rootProject.extra["goBin"] as String)
    npxCommand.set(rootProject.extra["npxBin"] as String)
    searchPath.set(rootProject.extra["toolPath"] as String)
    intermediateDir.set(layout.buildDirectory.dir("intermediates/arcane"))
    outputDirectory.set(layout.buildDirectory.dir("generated/arcaneAssets"))
}

androidComponents.onVariants { variant ->
    variant.sources.assets?.addGeneratedSourceDirectory(
        buildArcaneImage,
        BuildArcaneImage::outputDirectory,
    )
    // arcane-image.tar already holds a gzip-compressed OCI layer blob; skip APK re-compression.
    variant.androidResources.noCompress.add("assets/arcane-image.tar")
    variant.androidResources.noCompress.addAll(
        variant.artifacts.get(SingleArtifact.ASSETS).map { merged ->
            val root = merged.asFile
            root.resolve("uncompressed").walkTopDown().filter { it.isFile }
                .map { "assets/" + it.relativeTo(root).invariantSeparatorsPath }.sorted().toList()
        },
    )
}

dependencies {
    implementation(project(":core"))
    implementation(libs.androidx.activity.ktx)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.core.splashscreen)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.webkit)
    implementation(libs.androidx.window)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.material)
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
    androidTestImplementation(libs.androidx.room.runtime)
    androidTestImplementation(libs.androidx.lifecycle.runtime.ktx)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

@CacheableTask
abstract class GenerateSplashPortraits : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val portrait: RegularFileProperty

    @get:OutputDirectory
    abstract val resourceDirectory: DirectoryProperty

    @TaskAction
    fun generate() {
        val output = resourceDirectory.get().asFile
        output.deleteRecursively()
        var level = ImageIO.read(portrait.get().asFile)
        val sizes = listOf(
            "xxxhdpi" to 1152,
            "xxhdpi" to 864,
            "xhdpi" to 576,
            "hdpi" to 432,
            "mdpi" to 288,
            "ldpi" to 216,
        )
        for ((density, size) in sizes) {
            while (level.width / 2 >= size) level = resize(level, level.width / 2)
            val file = output.resolve("drawable-$density/mascot_splash_still.png")
            file.parentFile.mkdirs()
            ImageIO.write(resize(level, size), "png", file)
        }
    }

    private fun resize(source: BufferedImage, size: Int): BufferedImage {
        val image = BufferedImage(size, size, BufferedImage.TYPE_INT_ARGB_PRE)
        val graphics = image.createGraphics()
        try {
            graphics.setRenderingHint(
                RenderingHints.KEY_INTERPOLATION,
                RenderingHints.VALUE_INTERPOLATION_BICUBIC,
            )
            graphics.drawImage(source, 0, 0, size, size, null)
        } finally {
            graphics.dispose()
        }
        return image
    }
}

abstract class BuildArcaneImage : DefaultTask() {
    @get:Internal abstract val arcaneDir: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val arcaneSources: ConfigurableFileCollection

    @get:Input abstract val revision: Property<String>

    @get:Input abstract val commitTime: Property<String>

    @get:Internal abstract val goCommand: Property<String>

    @get:Internal abstract val npxCommand: Property<String>

    @get:Internal abstract val searchPath: Property<String>

    @get:Internal abstract val intermediateDir: DirectoryProperty

    @get:OutputDirectory abstract val outputDirectory: DirectoryProperty

    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction
    fun build() {
        val sourceRoot = arcaneDir.get().asFile
        val workDir = intermediateDir.get().asFile.apply { mkdirs() }
        buildFrontend(sourceRoot)
        val binary = File(workDir, "arcane")
        buildBackend(File(sourceRoot, "backend"), binary)
        packageOciImage(binary, workDir, outputDirectory.get().asFile)
    }

    private fun buildFrontend(sourceRoot: File) {
        val nodeModules = File(sourceRoot, "frontend/node_modules")
        if (!nodeModules.isDirectory) {
            execOperations.exec {
                workingDir(sourceRoot)
                environment("PATH", searchPath.get())
                commandLine(
                    npxCommand.get(),
                    "--yes",
                    PNPM_PACKAGE,
                    "install",
                    "--frozen-lockfile",
                    "--filter",
                    "./frontend...",
                )
            }
        }
        execOperations.exec {
            workingDir(sourceRoot)
            environment("PATH", searchPath.get())
            environment("NODE_OPTIONS", "--max-old-space-size=4096")
            commandLine(
                npxCommand.get(),
                "--yes",
                PNPM_PACKAGE,
                "--filter",
                "./frontend",
                "run",
                "build",
            )
        }
    }

    private fun buildBackend(backendDir: File, outputBinary: File) {
        execOperations.exec {
            workingDir(backendDir)
            environment("PATH", searchPath.get())
            environment("CGO_ENABLED", "0")
            environment("GOOS", "linux")
            environment("GOARCH", "arm64")
            environment("GOFLAGS", "-buildvcs=false")
            commandLine(
                goCommand.get(),
                "build",
                "-ldflags",
                "-w -s",
                "-trimpath",
                "-o",
                outputBinary.absolutePath,
                "./cmd/main.go",
            )
        }
    }

    private fun packageOciImage(binary: File, workDir: File, assetsDir: File) {
        assetsDir.deleteRecursively()
        assetsDir.mkdirs()

        val layerGzFile = File(workDir, "layer.tar.gz")
        val diffId = writeCompressedLayer(binary, layerGzFile)
        val layerGzSha = sha256File(layerGzFile)
        val layerGzSize = layerGzFile.length()

        val rev = revision.get()
        val created = commitTime.get()
        val imageRef = "rosetta/arcane:$rev"
        val canonicalRef = "docker.io/$imageRef"

        val configBytes = buildConfigJson(created, diffId).toByteArray(Charsets.UTF_8)
        val configSha = sha256Bytes(configBytes)

        val manifestBytes = buildManifestJson(
            configSha,
            configBytes.size.toLong(),
            layerGzSha,
            layerGzSize,
        ).toByteArray(Charsets.UTF_8)
        val manifestSha = sha256Bytes(manifestBytes)

        val indexBytes = buildIndexJson(
            manifestSha,
            manifestBytes.size.toLong(),
            canonicalRef,
            imageRef,
        ).toByteArray(Charsets.UTF_8)
        val layoutBytes = """{"imageLayoutVersion":"1.0.0"}""".toByteArray(Charsets.UTF_8)

        val tarFile = File(assetsDir, "arcane-image.tar")
        TarArchiveOutputStream(BufferedOutputStream(tarFile.outputStream())).use { tar ->
            tar.setLongFileMode(TarArchiveOutputStream.LONGFILE_POSIX)
            tar.setBigNumberMode(TarArchiveOutputStream.BIGNUMBER_POSIX)
            writeTarBytes(tar, "oci-layout", layoutBytes, 0x1A4)
            writeTarBytes(tar, "index.json", indexBytes, 0x1A4)
            writeTarBytes(tar, "blobs/sha256/$configSha", configBytes, 0x1A4)
            writeTarBytes(tar, "blobs/sha256/$manifestSha", manifestBytes, 0x1A4)
            writeTarFile(tar, "blobs/sha256/$layerGzSha", layerGzFile, 0x1A4)
        }

        val metadata = JsonOutput.toJson(
            mapOf(
                "imageRef" to imageRef,
                "digest" to "sha256:$manifestSha",
            ),
        )
        File(assetsDir, "arcane-image.json").writeText(metadata + "\n")
    }

    private fun writeCompressedLayer(binary: File, layerGzFile: File): String {
        val diffDigest = MessageDigest.getInstance("SHA-256")
        val caBundle = exportJdkCaCertificates()
        BufferedOutputStream(layerGzFile.outputStream()).use { fileOut ->
            GZIPOutputStream(fileOut).use { gzipOut ->
                DigestOutputStream(gzipOut, diffDigest).use { digestOut ->
                    TarArchiveOutputStream(digestOut).use { tar ->
                        tar.setLongFileMode(TarArchiveOutputStream.LONGFILE_POSIX)
                        tar.setBigNumberMode(TarArchiveOutputStream.BIGNUMBER_POSIX)
                        for ((dir, mode) in LAYER_DIRS) writeTarDir(tar, dir, mode)
                        writeTarFile(tar, "app/arcane", binary, 0x1ED)
                        writeTarBytes(
                            tar,
                            "etc/passwd",
                            PASSWD_CONTENT.toByteArray(Charsets.UTF_8),
                            0x1A4,
                        )
                        writeTarBytes(
                            tar,
                            "etc/group",
                            GROUP_CONTENT.toByteArray(Charsets.UTF_8),
                            0x1A4,
                        )
                        writeTarBytes(
                            tar,
                            "etc/nsswitch.conf",
                            "hosts: files dns\n".toByteArray(Charsets.UTF_8),
                            0x1A4,
                        )
                        writeTarBytes(tar, "etc/ssl/certs/ca-certificates.crt", caBundle, 0x1A4)
                    }
                }
            }
        }
        return toHex(diffDigest.digest())
    }

    private fun exportJdkCaCertificates(): ByteArray {
        val cacerts = File(System.getProperty("java.home"), "lib/security/cacerts")
        val store = KeyStore.getInstance(cacerts, "changeit".toCharArray())
        val encoder = Base64.getMimeEncoder(64, "\n".toByteArray(Charsets.US_ASCII))
        val out = ByteArrayOutputStream()
        val aliases = store.aliases().toList().sorted()
        for (alias in aliases) {
            val cert = store.getCertificate(alias) as? X509Certificate ?: continue
            out.write("-----BEGIN CERTIFICATE-----\n".toByteArray(Charsets.US_ASCII))
            out.write(encoder.encode(cert.encoded))
            out.write("\n-----END CERTIFICATE-----\n".toByteArray(Charsets.US_ASCII))
        }
        return out.toByteArray()
    }

    private fun buildConfigJson(created: String, diffId: String): String = JsonOutput.toJson(
        mapOf(
            "created" to created,
            "architecture" to "arm64",
            "os" to "linux",
            "config" to mapOf(
                "Env" to listOf(
                    "PATH=/app:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                    "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
                    "ARCANE_PORT=3552",
                    "ARCANE_ENVIRONMENT=production",
                    "ARCANE_IN_CONTAINER=true",
                ),
                "ExposedPorts" to mapOf("3552/tcp" to emptyMap<String, Any>()),
                "Volumes" to mapOf("/app/data" to emptyMap<String, Any>()),
                "WorkingDir" to "/app",
                "Cmd" to listOf("/app/arcane"),
            ),
            "rootfs" to mapOf(
                "type" to "layers",
                "diff_ids" to listOf("sha256:$diffId"),
            ),
            "history" to listOf(
                mapOf("created" to created, "created_by" to "Rosetta Gradle BuildArcaneImage"),
            ),
        ),
    )

    private fun buildManifestJson(
        configSha: String,
        configSize: Long,
        layerSha: String,
        layerSize: Long,
    ): String = JsonOutput.toJson(
        mapOf(
            "schemaVersion" to 2,
            "mediaType" to "application/vnd.oci.image.manifest.v1+json",
            "config" to mapOf(
                "mediaType" to "application/vnd.oci.image.config.v1+json",
                "digest" to "sha256:$configSha",
                "size" to configSize,
            ),
            "layers" to listOf(
                mapOf(
                    "mediaType" to "application/vnd.oci.image.layer.v1.tar+gzip",
                    "digest" to "sha256:$layerSha",
                    "size" to layerSize,
                ),
            ),
        ),
    )

    private fun buildIndexJson(
        manifestSha: String,
        manifestSize: Long,
        canonicalRef: String,
        shortRef: String,
    ): String = JsonOutput.toJson(
        mapOf(
            "schemaVersion" to 2,
            "mediaType" to "application/vnd.oci.image.index.v1+json",
            "manifests" to listOf(
                mapOf(
                    "mediaType" to "application/vnd.oci.image.manifest.v1+json",
                    "digest" to "sha256:$manifestSha",
                    "size" to manifestSize,
                    "platform" to mapOf("architecture" to "arm64", "os" to "linux"),
                    "annotations" to mapOf(
                        "io.containerd.image.name" to canonicalRef,
                        "org.opencontainers.image.ref.name" to shortRef,
                    ),
                ),
            ),
        ),
    )

    private fun writeTarDir(tar: TarArchiveOutputStream, name: String, mode: Int) {
        val entry = TarArchiveEntry(name).apply {
            this.mode = mode
            setModTime(0L)
        }
        tar.putArchiveEntry(entry)
        tar.closeArchiveEntry()
    }

    private fun writeTarBytes(
        tar: TarArchiveOutputStream,
        name: String,
        bytes: ByteArray,
        mode: Int,
    ) {
        val entry = TarArchiveEntry(name).apply {
            size = bytes.size.toLong()
            this.mode = mode
            setModTime(0L)
        }
        tar.putArchiveEntry(entry)
        tar.write(bytes)
        tar.closeArchiveEntry()
    }

    private fun writeTarFile(tar: TarArchiveOutputStream, name: String, file: File, mode: Int) {
        val entry = TarArchiveEntry(name).apply {
            size = file.length()
            this.mode = mode
            setModTime(0L)
        }
        tar.putArchiveEntry(entry)
        file.inputStream().buffered().use { it.copyTo(tar) }
        tar.closeArchiveEntry()
    }

    private fun sha256Bytes(bytes: ByteArray): String =
        toHex(MessageDigest.getInstance("SHA-256").digest(bytes))

    private fun sha256File(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().buffered().use { input ->
            val buffer = ByteArray(65536)
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return toHex(digest.digest())
    }

    private fun toHex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    private companion object {
        const val PNPM_PACKAGE = "pnpm@12.22.0"
        const val PASSWD_CONTENT =
            "root:x:0:0:root:/root:/sbin/nologin\narcane:x:2000:2000:arcane:/app:/sbin/nologin\n"
        const val GROUP_CONTENT = "root:x:0:\narcane:x:2000:\n"
        val LAYER_DIRS = listOf(
            "app/" to 0x1ED,
            "app/data/" to 0x1ED,
            "builds/" to 0x1ED,
            "etc/" to 0x1ED,
            "etc/ssl/" to 0x1ED,
            "etc/ssl/certs/" to 0x1ED,
            "tmp/" to 0x3FF,
            "var/" to 0x1ED,
            "var/run/" to 0x1ED,
        )
    }
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val generate = tasks.register<GenerateSplashPortraits>("generate${name}SplashPortraits") {
        // 静帧原件归档在 docs/design, 移动或清理该目录会改变 App 的构建输入。
        portrait.set(repository.file("docs/design/mascot-splash-still.png"))
    }
    variant.sources.res?.addGeneratedSourceDirectory(
        generate,
        GenerateSplashPortraits::resourceDirectory,
    )
}
