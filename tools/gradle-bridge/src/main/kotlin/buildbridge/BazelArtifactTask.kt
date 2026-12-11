package buildbridge

import java.io.File
import java.nio.file.Path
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
}
