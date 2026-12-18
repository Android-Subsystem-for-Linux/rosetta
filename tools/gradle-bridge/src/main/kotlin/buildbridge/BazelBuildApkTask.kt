package buildbridge

import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.work.DisableCachingByDefault

/**
 * Delegates APK compilation and packaging entirely to Bazel, optionally applies Android Studio's
 * Generate Signed APK wizard keystore locally, and emits standard AGP `output-metadata.json`.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelBuildApkTask : BazelArtifactTask() {
    @get:Input
    abstract val apkFileName: Property<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun buildApk() {
        val workspaceDir = File(workspaceDirPath.get())
        val target = bazelTarget.get()
        val builtApk = buildBazelArtifact(workspaceDir, ".apk")

        val outDirFile = outputDir.get().asFile
        if (outDirFile.exists()) {
            outDirFile.listFiles()?.forEach { it.deleteRecursively() }
        }
        outDirFile.mkdirs()

        val destApk = File(outDirFile, apkFileName.get())
        val signing = injectedSigning()
        if (signing.isConfigured) {
            IdeSigningHelper.reSign(builtApk, destApk.toPath(), signing, minSdk.get(), isApk = true)
            logger.lifecycle("Re-signed APK with IDE keystore (${signing.keyAlias})")
        } else {
            Files.copy(builtApk, destApk.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }

        val metadataFile = writeOutputMetadata(outDirFile, destApk.name)
        val modelOut = ideModelFile.orNull?.asFile
        if (modelOut != null && modelOut.canonicalPath != metadataFile.canonicalPath) {
            val relToApk = relativeUnixPath(modelOut.parentFile, destApk)
            writeOutputMetadataFile(modelOut, relToApk)
        }
        val exportedApk = exportToIdeDirIfConfigured(destApk, "APK")
        val effectiveMetadata = if (exportedApk.canonicalPath != destApk.canonicalPath) {
            writeOutputMetadata(exportedApk.parentFile, exportedApk.name)
        } else {
            metadataFile
        }
        val mirroredApk = IdeSigningHelper.mirrorToWorkspaceOutputs(
            workspaceDir = workspaceDir,
            bazelArtifact = builtApk,
            materializedFile = destApk.toPath(),
            fallbackRelPath = "apk/${variantName.get()}/${destApk.name}",
        )
        IdeSigningHelper.writeListingRedirect(effectiveMetadata, File(redirectFilePath.get()))

        logger.lifecycle("Materialized Bazel APK ($target) -> $mirroredApk")
    }

    private fun writeOutputMetadata(outDirFile: File, fileName: String): File =
        writeOutputMetadataFile(File(outDirFile, "output-metadata.json"), fileName)

    private fun writeOutputMetadataFile(metadataFile: File, outputFile: String): File =
        writeListingMetadata(
            metadataFile = metadataFile,
            artifactType = "APK",
            artifactKind = "Directory",
            outputFile = outputFile,
            includeVersionInfo = true,
            minSdkVersionForDexing = minSdk.get(),
        )
}
