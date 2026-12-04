package com.github.rosetta.gradle

import java.io.File
import java.util.Properties
import org.gradle.api.GradleException
import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.api.artifacts.ExternalModuleDependency
import org.gradle.api.artifacts.type.ArtifactTypeDefinition
import org.gradle.api.file.RegularFile
import org.gradle.api.provider.Provider
import org.gradle.kotlin.dsl.create
import org.gradle.kotlin.dsl.registerTransform

/**
 * Resolves the Bazel executable required by `../.bazelversion`: prefers an explicit `bazel.bin`
 * override, then a suitable local `bazelisk` or version-matched `bazel`, and otherwise downloads
 * and SHA-256-verifies the official release binary on demand via the `bazelReleases` Ivy repo.
 */
class BazelToolchainPlugin : Plugin<Project> {
    override fun apply(project: Project) {
        val workspaceDir = project.rootDir.parentFile
        val bazelVersion = readBazelVersion(workspaceDir)
        val localProps = loadLocalProperties(workspaceDir, project.rootDir)
        val explicitBin = resolveOption(project, localProps, "bazel.bin", "BAZEL_BIN")
        val mode = parseMode(
            resolveOption(project, localProps, "bazel.toolchain.mode", "BAZEL_TOOLCHAIN_MODE")
                ?: "auto",
        )
        val platform = HostPlatform.current()
        val managedExecutable = registerManagedBazel(project, bazelVersion, platform)
        val extension = project.extensions.create<BazelToolchainExtension>("bazelToolchain")
        extension.version.set(bazelVersion)

        when {
            explicitBin != null -> {
                extension.source.set("explicit ($explicitBin)")
                extension.executable.set(
                    project.layout.file(
                        project.providers.provider {
                            val file = File(explicitBin)
                            if (!file.isFile || !file.canExecute()) {
                                throw GradleException("bazel.bin is not executable: $explicitBin")
                            }
                            file
                        },
                    ),
                )
            }

            mode == Mode.DOWNLOAD -> {
                extension.source.set("gradle-ivy (bazel $bazelVersion)")
                extension.executable.set(managedExecutable)
            }

            else -> wireDiscovery(
                project = project,
                workspaceDir = workspaceDir,
                bazelVersion = bazelVersion,
                mode = mode,
                managedExecutable = managedExecutable,
                extension = extension,
            )
        }
    }

    private fun wireDiscovery(
        project: Project,
        workspaceDir: File,
        bazelVersion: String,
        mode: Mode,
        managedExecutable: Provider<RegularFile>,
        extension: BazelToolchainExtension,
    ) {
        val providers = project.providers
        val localProvider = providers.of(LocalBazelValueSource::class.java) {
            parameters.expectedVersion.set(bazelVersion)
            parameters.workspaceDir.set(workspaceDir)
            parameters.ambientPath.set(providers.environmentVariable("PATH").orElse(""))
            parameters.userHome.set(providers.systemProperty("user.home").orElse(""))
            parameters.localAppData.set(providers.environmentVariable("LOCALAPPDATA").orElse(""))
            parameters.programData.set(providers.environmentVariable("ProgramData").orElse(""))
            parameters.loginShell.set(providers.environmentVariable("SHELL").orElse(""))
            parameters.osName.set(providers.systemProperty("os.name").orElse(""))
            parameters.osArch.set(providers.systemProperty("os.arch").orElse(""))
        }

        if (mode == Mode.LOCAL) {
            extension.source.set("local")
            extension.executable.set(
                project.layout.file(
                    localProvider.map(::File).orElse(
                        providers.provider {
                            throw GradleException(
                                "No suitable Bazel $bazelVersion or bazelisk found locally " +
                                    "(bazel.toolchain.mode=local). Install bazelisk or Bazel " +
                                    "$bazelVersion, set bazel.bin, or use bazel.toolchain.mode=auto.",
                            )
                        },
                    ),
                ),
            )
            return
        }

        val discovered = localProvider.orNull
        if (discovered != null) {
            extension.source.set("local ($discovered)")
            extension.executable.fileValue(File(discovered))
        } else {
            extension.source.set("gradle-ivy (bazel $bazelVersion)")
            extension.executable.set(managedExecutable)
        }
    }

    private fun registerManagedBazel(
        project: Project,
        bazelVersion: String,
        platform: HostPlatform,
    ): Provider<RegularFile> {
        val binaryDep = project.configurations.dependencyScope("bazelToolchainBinaryDep")
        val binaryResolvable = project.configurations.resolvable("bazelToolchainBinary") {
            extendsFrom(binaryDep.get())
        }
        val checksumDep = project.configurations.dependencyScope("bazelToolchainChecksumDep")
        val checksumResolvable = project.configurations.resolvable("bazelToolchainChecksum") {
            extendsFrom(checksumDep.get())
        }

        val binaryModule = project.dependencies.create(
            "$BAZEL_MODULE:$bazelVersion",
        ) as ExternalModuleDependency
        binaryModule.isTransitive = false
        binaryModule.artifact {
            name = "bazel"
            classifier = platform.classifier
            type = platform.binaryType
            extension = platform.binaryExtension
        }
        project.dependencies.add(binaryDep.name, binaryModule)

        val checksumModule = project.dependencies.create(
            "$BAZEL_MODULE:$bazelVersion",
        ) as ExternalModuleDependency
        checksumModule.isTransitive = false
        checksumModule.artifact {
            name = "bazel"
            classifier = platform.classifier
            type = "sha256"
            extension = platform.checksumExtension
        }
        project.dependencies.add(checksumDep.name, checksumModule)

        val rawArtifactTypes = setOf(platform.binaryType, platform.binaryExtension)
        for (rawType in rawArtifactTypes) {
            project.dependencies.registerTransform(PrepareBazelExecutable::class) {
                from.attribute(ArtifactTypeDefinition.ARTIFACT_TYPE_ATTRIBUTE, rawType)
                to.attribute(
                    ArtifactTypeDefinition.ARTIFACT_TYPE_ATTRIBUTE,
                    PrepareBazelExecutable.EXECUTABLE_ARTIFACT_TYPE,
                )
                parameters {
                    checksumFiles.from(checksumResolvable)
                    expectedAssetName.set(platform.releaseAssetName(bazelVersion))
                    executableName.set(platform.executableName)
                }
            }
        }

        val executableView = binaryResolvable.flatMap { config ->
            config.incoming.artifactView {
                attributes {
                    attribute(
                        ArtifactTypeDefinition.ARTIFACT_TYPE_ATTRIBUTE,
                        PrepareBazelExecutable.EXECUTABLE_ARTIFACT_TYPE,
                    )
                }
            }.files.elements
        }
        return project.layout.file(executableView.map { it.single().asFile })
    }

    private fun readBazelVersion(workspaceDir: File): String {
        val file = workspaceDir.resolve(".bazelversion")
        if (!file.isFile) {
            throw GradleException("Missing .bazelversion at ${file.absolutePath}")
        }
        return file.readText(Charsets.UTF_8).trim().ifEmpty {
            throw GradleException(".bazelversion is empty: ${file.absolutePath}")
        }
    }

    private fun loadLocalProperties(vararg dirs: File): Properties = Properties().apply {
        dirs.distinct()
            .map { it.resolve("local.properties") }
            .filter { it.isFile }
            .forEach { file -> file.reader(Charsets.UTF_8).use { load(it) } }
    }

    private fun resolveOption(
        project: Project,
        localProps: Properties,
        propertyName: String,
        envName: String,
    ): String? = project.providers.gradleProperty(propertyName).orNull?.trim()?.ifEmpty { null }
        ?: project.providers.environmentVariable(envName).orNull?.trim()?.ifEmpty { null }
        ?: localProps.getProperty(propertyName)?.trim()?.ifEmpty { null }

    private fun parseMode(raw: String): Mode = when (raw.lowercase()) {
        "auto" -> Mode.AUTO

        "local" -> Mode.LOCAL

        "download" -> Mode.DOWNLOAD

        else -> throw GradleException(
            "Invalid bazel.toolchain.mode '$raw' (expected auto, local, or download)",
        )
    }

    private enum class Mode { AUTO, LOCAL, DOWNLOAD }

    companion object {
        private const val BAZEL_MODULE = "com.github.bazelbuild:bazel"
    }
}
