package buildbridge

import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.TaskAction
import org.gradle.work.DisableCachingByDefault

/**
 * Delegates Android App Bundle (.aab) compilation and packaging entirely to Bazel, optionally
 * re-signs with Android Studio's Generate Signed Bundle wizard keystore locally, and emits AGP's
 * standard bundle listing model and redirect file for IDE locate/analyze support.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelBuildBundleTask : BazelArtifactTask() {
    @get:Input
    abstract val finalBundleFilePath: Property<String>

    @get:Input
    abstract val bundleIdeModelPath: Property<String>

    @TaskAction
    fun buildBundle() {
        val workspaceDir = File(workspaceDirPath.get())
        val target = bazelTarget.get()
        val builtAab = buildBazelArtifact(workspaceDir, ".aab")

        val destAab = File(finalBundleFilePath.get())
        destAab.parentFile?.mkdirs()

        val signing = injectedSigning()
        if (signing.isConfigured) {
            IdeSigningHelper.reSign(
                builtAab,
                destAab.toPath(),
                signing,
                minSdk.get(),
                isApk = false,
            )
            logger.lifecycle("Re-signed AAB with IDE keystore (${signing.keyAlias})")
        } else {
            Files.deleteIfExists(destAab.toPath())
            Files.copy(builtAab, destAab.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }

        val effectiveAab = exportToIdeDirIfConfigured(destAab, "AAB")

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

    private fun writeBundleIdeModel(modelFile: File, bundleFile: File): File = writeListingMetadata(
        metadataFile = modelFile,
        artifactType = "BUNDLE",
        artifactKind = "File",
        outputFile = relativeUnixPath(modelFile.parentFile, bundleFile),
    )
}
