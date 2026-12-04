package com.github.rosetta.gradle

import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import org.gradle.api.GradleException
import org.gradle.api.artifacts.transform.InputArtifact
import org.gradle.api.artifacts.transform.TransformAction
import org.gradle.api.artifacts.transform.TransformOutputs
import org.gradle.api.artifacts.transform.TransformParameters
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.FileSystemLocation
import org.gradle.api.provider.Property
import org.gradle.api.provider.Provider
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity

/**
 * Verifies a Bazel binary resolved from the Ivy repository against its matching `.sha256` artifact
 * and materializes an executable copy inside Gradle's local transform cache without mutating the
 * read-only `modules-2` cache.
 */
abstract class PrepareBazelExecutable : TransformAction<PrepareBazelExecutable.Parameters> {
    interface Parameters : TransformParameters {
        @get:InputFiles
        @get:PathSensitive(PathSensitivity.NONE)
        val checksumFiles: ConfigurableFileCollection

        @get:Input
        val expectedAssetName: Property<String>

        @get:Input
        val executableName: Property<String>
    }

    @get:InputArtifact
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val inputArtifact: Provider<FileSystemLocation>

    override fun transform(outputs: TransformOutputs) {
        val raw = inputArtifact.get().asFile
        val checksumFile = parameters.checksumFiles.singleFile
        val expectedAsset = parameters.expectedAssetName.get()
        val expectedSha256 = parseChecksum(checksumFile, expectedAsset)
        val actualSha256 = sha256(raw)
        if (actualSha256 != expectedSha256) {
            throw GradleException(
                "Bazel binary SHA-256 mismatch for ${raw.name}: expected $expectedSha256 " +
                    "(from ${checksumFile.name}), got $actualSha256",
            )
        }
        val executable = outputs.file(parameters.executableName.get())
        Files.copy(raw.toPath(), executable.toPath(), StandardCopyOption.REPLACE_EXISTING)
        if (!executable.setExecutable(true, false)) {
            throw GradleException("Failed to mark Bazel binary executable: $executable")
        }
    }

    private fun parseChecksum(checksumFile: File, expectedAsset: String): String {
        val line = checksumFile.readLines(Charsets.UTF_8)
            .map { it.trim() }
            .firstOrNull { it.isNotEmpty() }
            ?: throw GradleException("Empty SHA-256 checksum file: ${checksumFile.absolutePath}")
        val tokens = line.split(Regex("\\s+"))
        val digest = tokens[0].lowercase()
        if (!SHA256_REGEX.matches(digest)) {
            throw GradleException(
                "Invalid SHA-256 digest in ${checksumFile.name}: '${tokens[0]}'",
            )
        }
        if (tokens.size >= 2) {
            val listedAsset = tokens[1].removePrefix("*")
            if (listedAsset != expectedAsset) {
                throw GradleException(
                    "Checksum asset mismatch in ${checksumFile.name}: " +
                        "expected '$expectedAsset', found '$listedAsset'",
                )
            }
        }
        return digest
    }

    companion object {
        internal const val EXECUTABLE_ARTIFACT_TYPE = "rosetta-bazel-executable"

        private val SHA256_REGEX = Regex("^[0-9a-f]{64}$")

        internal fun sha256(file: File): String {
            val digest = MessageDigest.getInstance("SHA-256")
            val buf = ByteArray(64 * 1024)
            file.inputStream().use { input ->
                while (true) {
                    val n = input.read(buf)
                    if (n < 0) break
                    digest.update(buf, 0, n)
                }
            }
            return digest.digest().joinToString("") { "%02x".format(it) }
        }
    }
}
