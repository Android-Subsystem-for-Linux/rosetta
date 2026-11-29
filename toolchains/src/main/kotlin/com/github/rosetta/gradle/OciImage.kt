package com.github.rosetta.gradle

import groovy.json.JsonOutput
import java.io.BufferedOutputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.DigestOutputStream
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.util.Base64
import java.util.zip.GZIPOutputStream
import org.apache.commons.compress.archivers.tar.TarArchiveEntry
import org.apache.commons.compress.archivers.tar.TarArchiveOutputStream
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.MapProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.CacheableTask
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

/**
 * Packages one static linux/arm64 program and the JDK's CA certificates as a single-layer OCI
 * image layout, `<name>-image.tar`, with `<name>-image.json` naming its reference and digest.
 * Tar entries carry mtime 0 and the image records the source commit time, so the same inputs
 * give the same digest. The tag is the manifest digest prefix: an APK whose image content changed
 * always carries a reference the device does not have yet, so the App loads it and recreates the
 * container instead of keeping the old one.
 */
@CacheableTask
abstract class OciImage : DefaultTask() {
    @get:Input
    abstract val imageName: Property<String>

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val program: RegularFileProperty

    /** Path of the program in the image, such as `app/arcane`. */
    @get:Input
    abstract val programPath: Property<String>

    @get:Input
    abstract val created: Property<String>

    /** Directories created in the layer with their modes. */
    @get:Input
    abstract val directories: MapProperty<String, Int>

    /** Text files written into the layer with mode 0644. */
    @get:Input
    abstract val files: MapProperty<String, String>

    @get:Input
    abstract val environment: ListProperty<String>

    @get:Input
    abstract val exposedPorts: ListProperty<String>

    @get:Input
    abstract val volumes: ListProperty<String>

    @get:Input
    abstract val workingDirectory: Property<String>

    @get:Internal
    abstract val intermediateDirectory: DirectoryProperty

    @get:OutputDirectory
    abstract val outputDirectory: DirectoryProperty

    @TaskAction
    fun build() {
        val assets = outputDirectory.get().asFile
        assets.deleteRecursively()
        assets.mkdirs()
        val work = intermediateDirectory.get().asFile.apply { mkdirs() }

        val layer = File(work, "layer.tar.gz")
        val diffId = writeLayer(layer)
        val layerSha = sha256(layer)
        val name = imageName.get()

        val config = configJson(diffId).toByteArray()
        val configSha = sha256(config)
        val manifest = JsonOutput.toJson(
            mapOf(
                "schemaVersion" to 2,
                "mediaType" to "application/vnd.oci.image.manifest.v1+json",
                "config" to descriptor("config.v1+json", configSha, config.size.toLong()),
                "layers" to listOf(descriptor("layer.v1.tar+gzip", layerSha, layer.length())),
            ),
        ).toByteArray()
        val manifestSha = sha256(manifest)
        val imageRef = "rosetta/$name:${manifestSha.take(12)}"
        val index = JsonOutput.toJson(
            mapOf(
                "schemaVersion" to 2,
                "mediaType" to "application/vnd.oci.image.index.v1+json",
                "manifests" to listOf(
                    descriptor("manifest.v1+json", manifestSha, manifest.size.toLong()) + mapOf(
                        "platform" to mapOf("architecture" to "arm64", "os" to "linux"),
                        "annotations" to mapOf(
                            "io.containerd.image.name" to "docker.io/$imageRef",
                            "org.opencontainers.image.ref.name" to imageRef,
                        ),
                    ),
                ),
            ),
        ).toByteArray()

        tar(File(assets, "$name-image.tar").outputStream()) { tar ->
            tar.bytes("oci-layout", """{"imageLayoutVersion":"1.0.0"}""".toByteArray(), FILE)
            tar.bytes("index.json", index, FILE)
            tar.bytes("blobs/sha256/$configSha", config, FILE)
            tar.bytes("blobs/sha256/$manifestSha", manifest, FILE)
            tar.file("blobs/sha256/$layerSha", layer, FILE)
        }
        val metadata = mapOf("imageRef" to imageRef, "digest" to "sha256:$manifestSha")
        File(assets, "$name-image.json").writeText(JsonOutput.toJson(metadata) + "\n")
    }

    private fun writeLayer(layer: File): String {
        val diff = MessageDigest.getInstance("SHA-256")
        val stream =
            DigestOutputStream(GZIPOutputStream(BufferedOutputStream(layer.outputStream())), diff)
        tar(stream) { tar ->
            for ((directory, mode) in directories.get()) tar.directory(directory, mode)
            tar.file(programPath.get(), program.get().asFile, EXECUTABLE)
            for ((path, text) in files.get()) tar.bytes(path, text.toByteArray(), FILE)
            tar.bytes("etc/ssl/certs/ca-certificates.crt", jdkCertificates(), FILE)
        }
        return hex(diff.digest())
    }

    private fun configJson(diffId: String): String = JsonOutput.toJson(
        mapOf(
            "created" to created.get(),
            "architecture" to "arm64",
            "os" to "linux",
            "config" to mapOf(
                "Env" to environment.get(),
                "ExposedPorts" to exposedPorts.get().associateWith { emptyMap<String, Any>() },
                "Volumes" to volumes.get().associateWith { emptyMap<String, Any>() },
                "WorkingDir" to workingDirectory.get(),
                "Cmd" to listOf("/" + programPath.get()),
            ),
            "rootfs" to mapOf("type" to "layers", "diff_ids" to listOf("sha256:$diffId")),
            "history" to listOf(
                mapOf("created" to created.get(), "created_by" to "Rosetta Gradle OciImage"),
            ),
        ),
    )

    private fun descriptor(type: String, sha: String, size: Long) = mapOf(
        "mediaType" to "application/vnd.oci.image.$type",
        "digest" to "sha256:$sha",
        "size" to size,
    )

    private fun jdkCertificates(): ByteArray {
        val cacerts = File(System.getProperty("java.home"), "lib/security/cacerts")
        val store = KeyStore.getInstance(cacerts, "changeit".toCharArray())
        val encoder = Base64.getMimeEncoder(64, "\n".toByteArray())
        val out = ByteArrayOutputStream()
        for (alias in store.aliases().toList().sorted()) {
            val certificate = store.getCertificate(alias) as? X509Certificate ?: continue
            out.write("-----BEGIN CERTIFICATE-----\n".toByteArray())
            out.write(encoder.encode(certificate.encoded))
            out.write("\n-----END CERTIFICATE-----\n".toByteArray())
        }
        return out.toByteArray()
    }

    private fun tar(stream: java.io.OutputStream, write: (TarArchiveOutputStream) -> Unit) {
        TarArchiveOutputStream(BufferedOutputStream(stream)).use { tar ->
            tar.setLongFileMode(TarArchiveOutputStream.LONGFILE_POSIX)
            tar.setBigNumberMode(TarArchiveOutputStream.BIGNUMBER_POSIX)
            write(tar)
        }
    }

    private fun TarArchiveOutputStream.directory(name: String, mode: Int) = entry(name, 0, mode) {}

    private fun TarArchiveOutputStream.bytes(name: String, bytes: ByteArray, mode: Int) =
        entry(name, bytes.size.toLong(), mode) { write(bytes) }

    private fun TarArchiveOutputStream.file(name: String, file: File, mode: Int) =
        entry(name, file.length(), mode) { file.inputStream().buffered().use { it.copyTo(this) } }

    private fun TarArchiveOutputStream.entry(
        name: String,
        size: Long,
        mode: Int,
        body: TarArchiveOutputStream.() -> Unit,
    ) {
        val entry = TarArchiveEntry(name)
        if (!entry.isDirectory) entry.size = size
        entry.mode = mode
        entry.setModTime(0L)
        putArchiveEntry(entry)
        body()
        closeArchiveEntry()
    }

    private fun sha256(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().buffered().use { input ->
            val buffer = ByteArray(1 shl 16)
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return hex(digest.digest())
    }

    private fun sha256(bytes: ByteArray): String =
        hex(MessageDigest.getInstance("SHA-256").digest(bytes))

    private fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    private companion object {
        const val FILE = 0x1A4 // 0644
        const val EXECUTABLE = 0x1ED // 0755
    }
}
