package buildbridge

import com.android.build.api.artifact.Artifacts
import com.android.build.api.artifact.SingleArtifact
import com.android.build.api.artifact.impl.ArtifactsImpl
import com.android.build.api.artifact.impl.OutOperationRequestImpl
import com.android.build.api.component.analytics.AnalyticsEnabledArtifacts
import com.android.build.api.variant.ApplicationAndroidComponentsExtension
import com.android.build.gradle.internal.scope.InternalArtifactType
import com.android.build.gradle.internal.tasks.BundleIdeModelProducerTask
import com.android.build.gradle.internal.tasks.FinalizeBundleTask
import com.android.build.gradle.internal.tasks.ListingFileRedirectTask
import com.android.build.gradle.internal.tasks.RedirectIdeBundleOutputsTask
import java.io.File
import org.gradle.api.Project
import org.gradle.api.file.RegularFile
import org.gradle.api.provider.Provider
import org.gradle.api.tasks.TaskProvider
import org.gradle.kotlin.dsl.register

/**
 * Wires AGP application variants (`assemble*`, `bundle*`, and `androidTest`) to Bazel-backed
 * tasks while preserving AGP's listing models, redirect files, and Generate Signed wizard flows.
 */
internal object BazelArtifactWiring {
    fun wire(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        ext: BazelIdeExtension,
    ) {
        val components = project.extensions.getByType(
            ApplicationAndroidComponentsExtension::class.java,
        )
        components.onVariants { variant ->
            val signing = IdeSigningHelper.readInjectedSigning(project)
            val ideExportDir = IdeSigningHelper.readIdeExportDir(project, variant.name)
            ext.apkTargets[variant.name]?.let { target ->
                val cap = variant.name.replaceFirstChar(Char::uppercaseChar)
                val taskProvider = registerApkTask(
                    project,
                    workspaceDir,
                    bazelExe,
                    versions,
                    appVersion,
                    "bazelBuild${cap}Apk",
                    target,
                    variant.applicationId,
                    variant.name,
                    signing,
                    ideExportDir,
                )
                variant.artifacts
                    .use(taskProvider)
                    .wiredWith(BazelBuildApkTask::outputDir)
                    .toCreate(SingleArtifact.APK)
                (
                    unwrapArtifacts(variant.artifacts)
                        .use(taskProvider)
                        .wiredWith(BazelBuildApkTask::ideModelFile) as
                        OutOperationRequestImpl<*, RegularFile>
                    ).toCreate(InternalArtifactType.APK_IDE_MODEL)
                rewireAssemble(project, cap, taskProvider)
            }

            ext.bundleTargets[variant.name]?.let { target ->
                val cap = variant.name.replaceFirstChar(Char::uppercaseChar)
                val taskProvider = registerBundleTask(
                    project,
                    workspaceDir,
                    bazelExe,
                    versions,
                    appVersion,
                    "bazelBuild${cap}Bundle",
                    target,
                    variant.applicationId,
                    variant.name,
                    signing,
                    ideExportDir,
                )
                (
                    unwrapArtifacts(variant.artifacts)
                        .use(taskProvider)
                        .wiredWith(BazelBuildBundleTask::ideModelFile) as
                        OutOperationRequestImpl<*, RegularFile>
                    ).toCreate(InternalArtifactType.BUNDLE_IDE_MODEL)
                rewireBundle(project, cap, taskProvider)
            }

            val androidTest = variant.androidTest
            val testTarget = androidTest?.let { ext.apkTargets[it.name] }
            if (androidTest != null && testTarget != null) {
                val cap = androidTest.name.replaceFirstChar(Char::uppercaseChar)
                val taskProvider = registerApkTask(
                    project,
                    workspaceDir,
                    bazelExe,
                    versions,
                    appVersion,
                    "bazelBuild${cap}Apk",
                    testTarget,
                    androidTest.applicationId,
                    androidTest.name,
                    IdeSigningHelper.InjectedSigning(),
                    "",
                )
                androidTest.artifacts
                    .use(taskProvider)
                    .wiredWith(BazelBuildApkTask::outputDir)
                    .toCreate(SingleArtifact.APK)
                (
                    unwrapArtifacts(androidTest.artifacts)
                        .use(taskProvider)
                        .wiredWith(BazelBuildApkTask::ideModelFile) as
                        OutOperationRequestImpl<*, RegularFile>
                    ).toCreate(InternalArtifactType.APK_IDE_MODEL)
                rewireAssemble(project, cap, taskProvider)
            }
        }
    }

    private fun registerApkTask(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        taskName: String,
        bazelTarget: String,
        appId: Provider<String>,
        variantName: String,
        signing: IdeSigningHelper.InjectedSigning,
        ideExportDir: String,
    ) = project.tasks.register<BazelBuildApkTask>(taskName) {
        description = "Builds $variantName APK via Bazel ($bazelTarget)."
        configureCommon(
            workspaceDir,
            bazelExe,
            versions,
            appVersion,
            bazelTarget,
            appId,
            variantName,
            signing,
            ideExportDir,
        )
        apkFileName.set("${project.name}-$variantName.apk")
    }

    private fun registerBundleTask(
        project: Project,
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        taskName: String,
        bazelTarget: String,
        appId: Provider<String>,
        variantName: String,
        signing: IdeSigningHelper.InjectedSigning,
        ideExportDir: String,
    ) = project.tasks.register<BazelBuildBundleTask>(taskName) {
        description = "Builds $variantName App Bundle via Bazel ($bazelTarget)."
        configureCommon(
            workspaceDir,
            bazelExe,
            versions,
            appVersion,
            bazelTarget,
            appId,
            variantName,
            signing,
            ideExportDir,
        )
        finalBundleFilePath.set(
            project.layout.buildDirectory
                .file("outputs/bundle/$variantName/${project.name}-$variantName.aab")
                .map { it.asFile.absolutePath },
        )
        bundleIdeModelPath.set("")
    }

    private fun BazelArtifactTask.configureCommon(
        workspaceDir: File,
        bazelExe: File,
        versions: AndroidVersions,
        appVersion: AppVersion,
        bazelTarget: String,
        appId: Provider<String>,
        variantName: String,
        signing: IdeSigningHelper.InjectedSigning,
        ideExportDir: String,
    ) {
        group = "bazel"
        bazelExecutable.set(bazelExe.absolutePath)
        workspaceDirPath.set(workspaceDir.absolutePath)
        this.bazelTarget.set(bazelTarget)
        applicationId.set(appId)
        this.variantName.set(variantName)
        ndkVersion.set(versions.ndkVersion)
        minSdk.set(versions.minSdk)
        versionCode.set(appVersion.versionCode)
        versionName.set(appVersion.versionName)
        redirectFilePath.set("")
        ideExportDirPath.set(ideExportDir)
        signingStoreFile.set(signing.storeFile)
        signingStorePassword.set(signing.storePassword)
        signingKeyAlias.set(signing.keyAlias)
        signingKeyPassword.set(signing.keyPassword)
        signingStoreType.set(signing.storeType)
    }

    private fun rewireAssemble(
        project: Project,
        cap: String,
        taskProvider: TaskProvider<BazelBuildApkTask>,
    ) {
        project.gradle.projectsEvaluated {
            val bazelTask = taskProvider.get()
            bazelTask.setFinalizedBy(emptyList<Any>())
            val redirectName = "create${cap}ApkListingFileRedirect"
            if (project.tasks.names.contains(redirectName)) {
                val redirectTask = project.tasks
                    .named(redirectName, ListingFileRedirectTask::class.java)
                    .get()
                val redirectTargetPath = redirectTask.redirectFile.get().asFile.absolutePath
                taskProvider.configure { redirectFilePath.set(redirectTargetPath) }
                redirectTask.setDependsOn(listOf(bazelTask))
                redirectTask.onlyIf { false }
            }
            val assembleName = "assemble$cap"
            if (project.tasks.names.contains(assembleName)) {
                val assembleTask = project.tasks.named(assembleName).get()
                assembleTask.setDependsOn(listOf(bazelTask))
            }
        }
    }

    private fun rewireBundle(
        project: Project,
        cap: String,
        taskProvider: TaskProvider<BazelBuildBundleTask>,
    ) {
        project.gradle.projectsEvaluated {
            val signName = "sign${cap}Bundle"
            if (project.tasks.names.contains(signName)) {
                val signTask = project.tasks.named(signName, FinalizeBundleTask::class.java).get()
                val finalFile = signTask.finalBundleFile.get().asFile.absolutePath
                taskProvider.configure { finalBundleFilePath.set(finalFile) }
            }
            val modelName = "produce${cap}BundleIdeListingFile"
            if (project.tasks.names.contains(modelName)) {
                val modelTask = project.tasks
                    .named(modelName, BundleIdeModelProducerTask::class.java)
                    .get()
                val modelFile = modelTask.bundleIdeModel.get().asFile.absolutePath
                taskProvider.configure { bundleIdeModelPath.set(modelFile) }
            }
            val ideRedirectOutName = "redirectIdeBundleOutputs$cap"
            if (project.tasks.names.contains(ideRedirectOutName)) {
                val ideOutTask = project.tasks
                    .named(ideRedirectOutName, RedirectIdeBundleOutputsTask::class.java)
                    .get()
                val targetDir = ideOutTask.targetDir.get().asFile.absolutePath
                taskProvider.configure { ideExportDirPath.set(targetDir) }
            }
            val redirectName = "create${cap}BundleListingFileRedirect"
            if (project.tasks.names.contains(redirectName)) {
                val redirectTask = project.tasks
                    .named(redirectName, ListingFileRedirectTask::class.java)
                    .get()
                val redirectTargetPath = redirectTask.redirectFile.get().asFile.absolutePath
                taskProvider.configure { redirectFilePath.set(redirectTargetPath) }
                redirectTask.setDependsOn(listOf(taskProvider.get()))
                redirectTask.onlyIf { false }
            }
            val bazelTask = taskProvider.get()
            project.tasks.findByName("bundle$cap")?.setDependsOn(listOf(bazelTask))
            project.tasks.findByName(signName)?.apply {
                setDependsOn(listOf(bazelTask))
                onlyIf { false }
            }
        }
    }

    private tailrec fun unwrapArtifacts(artifacts: Artifacts): ArtifactsImpl = when (artifacts) {
        is ArtifactsImpl -> artifacts
        is AnalyticsEnabledArtifacts -> unwrapArtifacts(artifacts.delegate)
        else -> error("Unsupported Artifacts wrapper: ${artifacts.javaClass.name}")
    }
}
