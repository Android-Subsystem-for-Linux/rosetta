package buildbridge

import com.google.gson.GsonBuilder
import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import org.gradle.api.DefaultTask
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.OutputFile
import org.gradle.work.DisableCachingByDefault

/**
 * Shared Gradle task properties and helpers for Bazel-delegated Android artifact builds.
 */
@DisableCachingByDefault(because = "Delegates incremental compilation and remote caching to Bazel")
abstract class BazelArtifactTask : DefaultTask() {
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
    abstract val versionCode: Property<Int>

    @get:Input
    abstract val versionName: Property<String>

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

    internal fun buildBazelArtifact(workspaceDir: File, extension: String): Path =
        IdeSigningHelper.buildBazelArtifact(
            workspaceDir = workspaceDir,
            ndkVersion = ndkVersion.get(),
            bazel = bazelExecutable.get(),
            target = bazelTarget.get(),
            extension = extension,
            variantName = variantName.get(),
            logger = logger,
        )

    internal fun injectedSigning(): IdeSigningHelper.InjectedSigning =
        IdeSigningHelper.InjectedSigning(
            storeFile = signingStoreFile.get(),
            storePassword = signingStorePassword.get(),
            keyAlias = signingKeyAlias.get(),
            keyPassword = signingKeyPassword.get(),
            storeType = signingStoreType.get(),
        )

    internal fun exportToIdeDirIfConfigured(source: File, kindLabel: String): File {
        val exportDirPath = ideExportDirPath.get()
        if (exportDirPath.isBlank()) return source
        val exportDir = File(exportDirPath).apply { mkdirs() }
        val exported = File(exportDir, source.name)
        Files.copy(source.toPath(), exported.toPath(), StandardCopyOption.REPLACE_EXISTING)
        logger.lifecycle("Exported signed $kindLabel -> ${exported.absolutePath}")
        return exported
    }

    internal fun relativeUnixPath(fromDir: File, target: File): String = runCatching {
        fromDir.toPath().relativize(target.toPath()).toString()
    }.getOrElse { target.canonicalPath }.replace('\\', '/')

    internal fun writeListingMetadata(
        metadataFile: File,
        artifactType: String,
        artifactKind: String,
        outputFile: String,
        includeVersionInfo: Boolean = false,
        minSdkVersionForDexing: Int? = null,
    ): File {
        metadataFile.parentFile?.mkdirs()
        val element = linkedMapOf<String, Any>(
            "type" to "SINGLE",
            "filters" to emptyList<Any>(),
            "attributes" to emptyList<Any>(),
        )
        if (includeVersionInfo) {
            element["versionCode"] = versionCode.get()
            element["versionName"] = versionName.get()
        }
        element["outputFile"] = outputFile
        val metadata = linkedMapOf<String, Any>(
            "version" to 3,
            "artifactType" to linkedMapOf("type" to artifactType, "kind" to artifactKind),
            "applicationId" to applicationId.get(),
            "variantName" to variantName.get(),
            "elements" to listOf(element),
            "elementType" to "File",
        )
        if (minSdkVersionForDexing != null) {
            metadata["minSdkVersionForDexing"] = minSdkVersionForDexing
        }
        val json = GsonBuilder().setPrettyPrinting().create().toJson(metadata) + "\n"
        metadataFile.writeText(json, Charsets.UTF_8)
        return metadataFile
    }
}
