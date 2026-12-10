package buildbridge

import com.google.gson.GsonBuilder
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.OutputFile
import org.gradle.api.tasks.TaskAction
import org.gradle.work.DisableCachingByDefault

/**
 * Delegates APK compilation and packaging entirely to Bazel, optionally applies Android Studio's
 * Generate Signed APK wizard keystore locally, and emits standard AGP `output-metadata.json`.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelBuildApkTask : DefaultTask() {
    init {
        outputs.upToDateWhen { false }
    }

    @get:Input
    abstract val bazelExecutable: Property<String>

    @get:Input
    abstract val workspaceDirPath: Property<String>

    @get:Input
    abstract val bazelTarget: Property<String>

    @get:Input
    abstract val applicationId: Property<String>

    @get:Input
    abstract val variantName: Property<String>

    @get:Input
    abstract val apkFileName: Property<String>

    @get:Input
    abstract val ndkVersion: Property<String>

    @get:Input
    abstract val minSdk: Property<Int>

    @get:Input
    abstract val redirectFilePath: Property<String>

    @get:Input
    abstract val ideExportDirPath: Property<String>

    @get:Input
    abstract val signingStoreFile: Property<String>

    @get:Input
    abstract val signingStorePassword: Property<String>

    @get:Input
    abstract val signingKeyAlias: Property<String>

    @get:Input
    abstract val signingKeyPassword: Property<String>

    @get:Input
    abstract val signingStoreType: Property<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @get:OutputFile
    abstract val ideModelFile: RegularFileProperty

    @TaskAction
    fun buildApk() {
        val workspaceDir = File(workspaceDirPath.get())
        val target = bazelTarget.get()
        val builtApk = IdeSigningHelper.buildBazelArtifact(
            workspaceDir = workspaceDir,
            ndkVersion = ndkVersion.get(),
            bazel = bazelExecutable.get(),
            target = target,
            extension = ".apk",
            logger = logger,
        )

        val outDirFile = outputDir.get().asFile
        if (outDirFile.exists()) {
            outDirFile.listFiles()?.forEach { it.deleteRecursively() }
        }
        outDirFile.mkdirs()

        val destApk = File(outDirFile, apkFileName.get())
        val signing = IdeSigningHelper.InjectedSigning(
            storeFile = signingStoreFile.get(),
            storePassword = signingStorePassword.get(),
            keyAlias = signingKeyAlias.get(),
            keyPassword = signingKeyPassword.get(),
            storeType = signingStoreType.get(),
        )
        if (signing.isConfigured) {
            IdeSigningHelper.reSignApk(builtApk, destApk.toPath(), signing, minSdk.get())
            logger.lifecycle("Re-signed APK with IDE keystore (${signing.keyAlias})")
        } else {
            Files.copy(builtApk, destApk.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }

        val metadataFile = writeOutputMetadata(outDirFile, destApk.name)
        val modelOut = ideModelFile.orNull?.asFile
        if (modelOut != null && modelOut.canonicalPath != metadataFile.canonicalPath) {
            modelOut.parentFile?.mkdirs()
            val relToApk = runCatching {
                modelOut.parentFile.toPath().relativize(destApk.toPath()).toString()
            }.getOrElse { destApk.canonicalPath }.replace('\\', '/')
            writeOutputMetadataFile(modelOut, relToApk)
        }
        val exportDirPath = ideExportDirPath.get()
        val effectiveMetadata = if (exportDirPath.isNotBlank()) {
            val exportDir = File(exportDirPath).apply { mkdirs() }
            val exportedApk = File(exportDir, destApk.name)
            Files.copy(destApk.toPath(), exportedApk.toPath(), StandardCopyOption.REPLACE_EXISTING)
            val exportedMeta = writeOutputMetadata(exportDir, exportedApk.name)
            logger.lifecycle("Exported signed APK -> ${exportedApk.absolutePath}")
            exportedMeta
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

    private fun writeOutputMetadataFile(metadataFile: File, outputFile: String): File {
        val metadata = linkedMapOf(
            "version" to 3,
            "artifactType" to linkedMapOf("type" to "APK", "kind" to "Directory"),
            "applicationId" to applicationId.get(),
            "variantName" to variantName.get(),
            "elements" to listOf(
                linkedMapOf(
                    "type" to "SINGLE",
                    "filters" to emptyList<Any>(),
                    "attributes" to emptyList<Any>(),
                    "versionCode" to 1,
                    "versionName" to "1.0",
                    "outputFile" to outputFile,
                ),
            ),
            "elementType" to "File",
            "minSdkVersionForDexing" to minSdk.get(),
        )
        val json = GsonBuilder().setPrettyPrinting().create().toJson(metadata) + "\n"
        metadataFile.writeText(json, Charsets.UTF_8)
        return metadataFile
    }
}
