package buildlogic.cache

import org.gradle.caching.configuration.AbstractBuildCache

/**
 * Configuration-cache-safe Gradle remote build cache configuration.
 *
 * Intentionally holds only non-sensitive metadata (endpoint URL, instance name, workspace path,
 * and size cap). Authentication headers (`--remote_header`) are read live at service creation time
 * in [RemoteBuildCacheServiceFactory] so secrets are never serialized into Gradle's configuration cache.
 */
open class RemoteBuildCache : AbstractBuildCache() {
    var endpoint: String? = null
    var instanceName: String = ""
    var workspacePath: String? = null
    var maxEntrySizeBytes: Long = DEFAULT_MAX_ENTRY_SIZE_BYTES

    companion object {
        const val DEFAULT_MAX_ENTRY_SIZE_BYTES: Long = 128L * 1024 * 1024
    }
}
