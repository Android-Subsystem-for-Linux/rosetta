package buildlogic.cache

import java.io.File
import org.gradle.api.GradleException
import org.gradle.api.Plugin
import org.gradle.api.initialization.Settings

/**
 * Gradle Settings plugin (`build.remote.cache`) configuring local build cache and optional remote
 * build cache shared with Bazel (`grpcs://`/`grpc://` REAPI v2 and `https://`/`http://`).
 */
class RemoteCachePlugin : Plugin<Settings> {
    override fun apply(settings: Settings) {
        val workspaceDir = resolveWorkspaceDir(settings.settingsDir)
        val bazelConfig = BazelRemoteCacheConfig.parseWorkspace(workspaceDir)
        val providers = settings.providers

        val endpoint = nonBlank(providers.gradleProperty("bazel.remoteCache").orNull)
            ?: nonBlank(providers.environmentVariable("BAZEL_REMOTE_CACHE").orNull)
            ?: bazelConfig.endpoint
        val instanceName =
            nonBlank(providers.gradleProperty("bazel.remoteCache.instanceName").orNull)
                ?: nonBlank(providers.environmentVariable("BAZEL_REMOTE_INSTANCE_NAME").orNull)
                ?: bazelConfig.instanceName
        val push = providers.gradleProperty("bazel.remoteCache.push").orNull
            ?.let { parseStrictBoolean("bazel.remoteCache.push", it) }
            ?: providers.environmentVariable("BAZEL_REMOTE_CACHE_PUSH").orNull
                ?.let { parseStrictBoolean("BAZEL_REMOTE_CACHE_PUSH", it) }
            ?: bazelConfig.upload
            ?: true

        settings.buildCache {
            local {
                isEnabled = true
            }
            if (endpoint != null) {
                registerBuildCacheService(
                    RemoteBuildCache::class.java,
                    RemoteBuildCacheServiceFactory::class.java,
                )
                remote(RemoteBuildCache::class.java) {
                    this.endpoint = endpoint
                    this.instanceName = instanceName
                    this.workspacePath = workspaceDir.absolutePath
                    this.isPush = push
                }
            }
        }
    }

    private fun resolveWorkspaceDir(settingsDir: File): File {
        if (settingsDir.resolve(".bazelrc").isFile || settingsDir.resolve(".bazelrc.user").isFile) {
            return settingsDir
        }
        val parent = settingsDir.parentFile
        if (parent != null &&
            (parent.resolve(".bazelrc").isFile || parent.resolve(".bazelrc.user").isFile)
        ) {
            return parent
        }
        return parent ?: settingsDir
    }

    private fun nonBlank(raw: String?): String? = raw?.trim()?.ifEmpty { null }

    private fun parseStrictBoolean(name: String, raw: String): Boolean =
        when (raw.trim().lowercase()) {
            "true" -> true

            "false" -> false

            else -> throw GradleException(
                "Invalid boolean for $name: '$raw' (expected true or false)",
            )
        }
}
