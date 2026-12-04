package buildlogic.cache

import java.io.File
import org.gradle.api.GradleException
import org.gradle.caching.BuildCacheService
import org.gradle.caching.BuildCacheServiceFactory

/**
 * Runtime factory for [RemoteBuildCacheService]. Reads `--remote_header` live from the workspace
 * `.bazelrc` files here rather than during settings evaluation so secrets stay out of Gradle's
 * configuration cache.
 */
class RemoteBuildCacheServiceFactory : BuildCacheServiceFactory<RemoteBuildCache> {
    override fun createBuildCacheService(
        configuration: RemoteBuildCache,
        describer: BuildCacheServiceFactory.Describer,
    ): BuildCacheService {
        val endpoint = configuration.endpoint?.trim()?.takeIf { it.isNotEmpty() }
            ?: throw GradleException("RemoteBuildCache requires a non-empty endpoint")
        val headers = configuration.workspacePath
            ?.takeIf { it.isNotEmpty() }
            ?.let { BazelRemoteCacheConfig.parseWorkspace(File(it)).headers }
            ?: emptyMap()

        val lower = endpoint.lowercase()
        val client: RemoteCacheClient = when {
            lower.startsWith("grpcs://") || lower.startsWith("grpc://") -> {
                GrpcReapiCacheClient(endpoint, configuration.instanceName, headers)
            }

            lower.startsWith("https://") || lower.startsWith("http://") -> {
                HttpBazelCacheClient(endpoint, headers)
            }

            else -> {
                throw GradleException(
                    "Unsupported remote cache endpoint scheme: '$endpoint' " +
                        "(expected grpcs://, grpc://, https://, or http://)",
                )
            }
        }

        describer
            .type("Bazel remote build cache (${client.protocolName})")
            .config("endpoint", endpoint)
            .config("instanceName", configuration.instanceName.ifEmpty { "<default>" })
            .config("maxEntrySizeBytes", configuration.maxEntrySizeBytes.toString())

        return RemoteBuildCacheService(
            client = client,
            endpoint = endpoint,
            maxEntrySizeBytes = configuration.maxEntrySizeBytes,
        )
    }
}
