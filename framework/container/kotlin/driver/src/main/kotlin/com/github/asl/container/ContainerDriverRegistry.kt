package com.github.asl.container

import android.util.Log
import com.github.asl.foundation.split.FeatureNotInstalledException
import com.github.asl.foundation.split.SplitServiceCache
import kotlinx.coroutines.CancellationException

/**
 * Discovers installed [ContainerDriver] SPI contributors via [SplitServiceCache], automatically
 * refreshing when the Split APK fingerprint changes, and validates explicit optional-feature
 * annotation requests against installed drivers.
 */
class ContainerDriverRegistry private constructor(
    private val cache: SplitServiceCache<Map<String, ContainerDriver>>,
    private val featureAnnotations: List<FeatureAnnotation>,
) {
    /**
     * Maps an optional-feature OCI annotation to the Split feature ID that implements it.
     *
     * When [booleanFlag] is `true`, only `"true"` requests the feature (`"false"` and absent are
     * inactive; any other value fails with [IllegalArgumentException]). When `false`, any non-empty
     * value requests the feature.
     */
    data class FeatureAnnotation(
        val annotation: String,
        val featureId: String,
        val booleanFlag: Boolean = true,
    )

    constructor(
        drivers: Iterable<ContainerDriver>,
        featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
    ) : this(SplitServiceCache.static(normalize(drivers)), featureAnnotations)

    internal constructor(
        fingerprintProvider: () -> String,
        loader: () -> Iterable<ContainerDriver>,
        featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = fingerprintProvider,
            loader = { normalize(loader()) },
        ),
        featureAnnotations,
    )

    /** Returns the deterministic set of currently installed optional feature driver IDs. */
    fun installedIds(): Set<String> = cache.get(checkLive = true).keys

    /**
     * Validates that every explicitly requested optional feature in [annotations] has an installed
     * [ContainerDriver] and collects the `(driver, plan)` entries for [containerId].
     */
    fun planAll(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean = false,
    ): List<Pair<ContainerDriver, DriverPlan>> {
        val drivers = cache.get(checkLive = true)
        for (rule in featureAnnotations) {
            val raw = annotations[rule.annotation] ?: continue
            val requested = if (rule.booleanFlag) {
                ContainerDriver.parseBooleanFlag(annotations, rule.annotation) == true
            } else {
                raw.isNotEmpty()
            }
            if (requested && rule.featureId !in drivers) {
                throw FeatureNotInstalledException(rule.featureId, rule.annotation)
            }
        }
        return drivers.values.mapNotNull { driver ->
            driver.plan(containerId, annotations, isSubcontainer)?.let { driver to it }
        }
    }

    /**
     * Best-effort stop notification to all currently installed drivers; never aborts sibling
     * drivers or the container teardown flow, while propagating coroutine cancellation.
     */
    suspend fun onContainerStopped(containerId: String, peeker: SingletonPeeker) {
        for (driver in cache.get(checkLive = true).values) {
            try {
                driver.onContainerStopped(containerId, peeker)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                Log.w(
                    TAG,
                    "ContainerDriver ${driver.id} stop cleanup failed for $containerId",
                    error,
                )
            }
        }
    }

    /**
     * Best-effort post-removal notification to all currently installed drivers; never aborts
     * sibling drivers or the caller's container removal flow.
     */
    fun onContainerRemoved(containerId: String, dispatcher: SingletonDispatcher) {
        for (driver in cache.get(checkLive = true).values) {
            runCatching { driver.onContainerRemoved(containerId, dispatcher) }
                .onFailure { error ->
                    Log.w(
                        TAG,
                        "ContainerDriver ${driver.id} cleanup failed for $containerId",
                        error,
                    )
                }
        }
    }

    companion object {
        private const val TAG = "ContainerDriverRegistry"

        val DEFAULT_FEATURE_ANNOTATIONS: List<FeatureAnnotation> = listOf(
            FeatureAnnotation(ContainerAnnotations.GRAPHICS, "graphics", booleanFlag = true),
            FeatureAnnotation(
                ContainerAnnotations.GRAPHICS_VULKAN_DRIVER,
                "graphics",
                booleanFlag = false,
            ),
            FeatureAnnotation(ContainerAnnotations.AUDIO, "audio", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.CODEC, "codec", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.CAMERA, "camera", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.BLUETOOTH, "bluetooth", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.INFERENCE, "inference", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.TPM, "tpm", booleanFlag = true),
            FeatureAnnotation(ContainerAnnotations.TPM_NAME, "tpm", booleanFlag = false),
        )

        fun discover(
            featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
        ): ContainerDriverRegistry = ContainerDriverRegistry(
            cache = SplitServiceCache.discover(ContainerDriver::class.java, ::normalize),
            featureAnnotations = featureAnnotations,
        )

        private fun normalize(drivers: Iterable<ContainerDriver>): Map<String, ContainerDriver> =
            buildMap {
                for (driver in drivers.sortedBy { it.id }) {
                    check(driver.id.isNotBlank()) { "ContainerDriver id must not be blank" }
                    check(put(driver.id, driver) == null) {
                        "Duplicate ContainerDriver: ${driver.id}"
                    }
                }
            }
    }
}
