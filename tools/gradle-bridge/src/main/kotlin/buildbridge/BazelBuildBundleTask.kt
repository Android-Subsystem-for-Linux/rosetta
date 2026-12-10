package buildbridge

import com.google.gson.GsonBuilder
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import org.gradle.api.DefaultTask
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputFile
import org.gradle.api.tasks.TaskAction
import org.gradle.work.DisableCachingByDefault

/**
 * Delegates Android App Bundle (.aab) compilation and packaging entirely to Bazel, optionally
 * re-signs with Android Studio's Generate Signed Bundle wizard keystore locally, and emits AGP's
 * standard bundle listing model and redirect file for IDE locate/analyze support.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelBuildBundleTask : DefaultTask() {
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
    abstract val ndkVersion: Property<String>

    @get:Input
    abstract val minSdk: Property<Int>

    @get:Input
    abstract val finalBundleFilePath: Property<String>

    @get:Input
    abstract val bundleIdeModelPath: Property<String>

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

    @get:OutputFile
    abstract val ideModelFile: RegularFileProperty

    @TaskAction
    fun buildBundle() {
        val workspaceDir = File(workspaceDirPath.get())
        val target = bazelTarget.get()
        val builtAab = IdeSigningHelper.buildBazelArtifact(
            workspaceDir = workspaceDir,
            ndkVersion = ndkVersion.get(),
            bazel = bazelExecutable.get(),
            target = target,
            extension = ".aab",
            logger = logger,
        )

        val destAab = File(finalBundleFilePath.get())
        destAab.parentFile?.mkdirs()

        val signing = IdeSigningHelper.InjectedSigning(
            storeFile = signingStoreFile.get(),
            storePassword = signingStorePassword.get(),
            keyAlias = signingKeyAlias.get(),
            keyPassword = signingKeyPassword.get(),
            storeType = signingStoreType.get(),
        )
        if (signing.isConfigured) {
            IdeSigningHelper.reSignAab(builtAab, destAab.toPath(), signing, minSdk.get())
            logger.lifecycle("Re-signed AAB with IDE keystore (${signing.keyAlias})")
        } else {
            Files.deleteIfExists(destAab.toPath())
            Files.copy(builtAab, destAab.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }

        val exportDirPath = ideExportDirPath.get()
        val effectiveAab = if (exportDirPath.isNotBlank()) {
            val exportDir = File(exportDirPath).apply { mkdirs() }
            val exportedAab = File(exportDir, destAab.name)
            Files.copy(destAab.toPath(), exportedAab.toPath(), StandardCopyOption.REPLACE_EXISTING)
            logger.lifecycle("Exported signed AAB -> ${exportedAab.absolutePath}")
            exportedAab
        } else {
            destAab
        }

        val mirroredAab = IdeSigningHelper.mirrorToWorkspaceOutputs(
            workspaceDir = workspaceDir,
            bazelArtifact = builtAab,
            materializedFile = destAab.toPath(),
            fallbackRelPath = "bundle/${variantName.get()}/${destAab.name}",
        )
        val modelPath = bundleIdeModelPath.get()
        val resolvedModelFile = ideModelFile.orNull?.asFile
            ?: modelPath.takeIf(String::isNotBlank)?.let(::File)
        if (resolvedModelFile != null) {
            val modelFile = writeBundleIdeModel(resolvedModelFile, effectiveAab)
            if (modelPath.isNotBlank() &&
                File(modelPath).canonicalPath != modelFile.canonicalPath
            ) {
                writeBundleIdeModel(File(modelPath), effectiveAab)
            }
            IdeSigningHelper.writeListingRedirect(modelFile, File(redirectFilePath.get()))
        }

        logger.lifecycle("Materialized Bazel AAB ($target) -> $mirroredAab")
    }

    private fun writeBundleIdeModel(modelFile: File, bundleFile: File): File {
        modelFile.parentFile?.mkdirs()
        val relOutput = runCatching {
            modelFile.parentFile.toPath().relativize(bundleFile.toPath()).toString()
        }.getOrElse { bundleFile.canonicalPath }.replace('\\', '/')
        val metadata = linkedMapOf(
            "version" to 3,
            "artifactType" to linkedMapOf("type" to "BUNDLE", "kind" to "File"),
            "applicationId" to applicationId.get(),
            "variantName" to variantName.get(),
            "elements" to listOf(
                linkedMapOf(
                    "type" to "SINGLE",
                    "filters" to emptyList<Any>(),
                    "attributes" to emptyList<Any>(),
                    "outputFile" to relOutput,
                ),
            ),
            "elementType" to "File",
        )
        val json = GsonBuilder().setPrettyPrinting().create().toJson(metadata) + "\n"
        modelFile.writeText(json, Charsets.UTF_8)
        return modelFile
    }
}
