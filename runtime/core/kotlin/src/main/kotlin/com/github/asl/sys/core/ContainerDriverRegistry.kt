package com.github.asl.sys.core

import android.content.Context
import android.util.Log
import com.github.asl.foundation.ApkServiceLoader
import com.github.asl.parcel.hosted.ContainerDriver
import com.github.asl.parcel.hosted.DriverPlan
import com.github.asl.parcel.hosted.FeatureNotInstalledException

/**
 * Discovers installed [ContainerDriver] SPI contributors via [ApkServiceLoader], automatically
 * refreshing when the Split APK fingerprint changes, and validates explicit optional-feature
 * annotation requests against installed drivers.
 */
class ContainerDriverRegistry private constructor(
    private val fingerprintProvider: (() -> String)?,
    private val loader: (() -> Iterable<ContainerDriver>)?,
    private val featureAnnotations: List<FeatureAnnotation>,
    initialFingerprint: String,
    initialDrivers: Iterable<ContainerDriver>,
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

    private data class Snapshot(val fingerprint: String, val drivers: Map<String, ContainerDriver>)

    private val lock = Any()

    @Volatile
    private var snapshot = Snapshot(initialFingerprint, normalize(initialDrivers))

    constructor(
        drivers: Iterable<ContainerDriver>,
        featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
    ) : this(
        fingerprintProvider = null,
        loader = null,
        featureAnnotations = featureAnnotations,
        initialFingerprint = "",
        initialDrivers = drivers,
    )

    internal constructor(
        fingerprintProvider: () -> String,
        loader: () -> Iterable<ContainerDriver>,
        featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
    ) : this(
        fingerprintProvider = fingerprintProvider,
        loader = loader,
        featureAnnotations = featureAnnotations,
        initialFingerprint = fingerprintProvider(),
        initialDrivers = loader(),
    )

    /** Returns the deterministic set of currently installed optional feature driver IDs. */
    fun installedIds(): Set<String> = currentDrivers().keys

    /**
     * Validates that every explicitly requested optional feature in [annotations] has an installed
     * [ContainerDriver] and collects the auxiliary Employee [DriverPlan] entries for [containerId].
     */
    fun planAll(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean = false,
    ): List<DriverPlan> {
        val drivers = currentDrivers()
        for (rule in featureAnnotations) {
            val raw = annotations[rule.annotation] ?: continue
            val requested = if (rule.booleanFlag) {
                when (raw) {
                    "true" -> true

                    "false" -> false

                    else -> throw IllegalArgumentException(
                        "Invalid ${rule.annotation} value: $raw",
                    )
                }
            } else {
                raw.isNotEmpty()
            }
            if (requested && rule.featureId !in drivers) {
                throw FeatureNotInstalledException(rule.featureId, rule.annotation)
            }
        }
        return drivers.values.mapNotNull { driver ->
            driver.plan(containerId, annotations, isSubcontainer)
        }
    }

    /**
     * Best-effort post-removal notification to all currently installed drivers; never aborts
     * sibling drivers or the caller's container removal flow.
     */
    fun onContainerRemoved(context: Context, containerId: String) {
        for (driver in currentDrivers().values) {
            runCatching { driver.onContainerRemoved(context, containerId) }
                .onFailure { error ->
                    Log.w(
                        TAG,
                        "ContainerDriver ${driver.id} cleanup failed for $containerId",
                        error,
                    )
                }
        }
    }

    private fun currentDrivers(): Map<String, ContainerDriver> {
        val fpProvider = fingerprintProvider ?: return snapshot.drivers
        val reload = loader ?: return snapshot.drivers
        val live = fpProvider()
        val current = snapshot
        if (current.fingerprint == live) return current.drivers
        return synchronized(lock) {
            val latest = snapshot
            if (latest.fingerprint == live) {
                latest.drivers
            } else {
                val updated = Snapshot(live, normalize(reload()))
                snapshot = updated
                updated.drivers
            }
        }
    }

    companion object {
        private const val TAG = "ContainerDriverRegistry"

        val DEFAULT_FEATURE_ANNOTATIONS: List<FeatureAnnotation> = listOf(
            FeatureAnnotation("dev.asl.display", "display", booleanFlag = true),
            FeatureAnnotation("dev.asl.display.vulkan-driver", "display", booleanFlag = false),
            FeatureAnnotation("dev.asl.audio", "audio", booleanFlag = true),
            FeatureAnnotation("dev.asl.codec", "codec", booleanFlag = true),
            FeatureAnnotation("dev.asl.camera", "camera", booleanFlag = true),
            FeatureAnnotation("dev.asl.bluetooth", "bluetooth", booleanFlag = true),
            FeatureAnnotation("dev.asl.tpm", "tpm", booleanFlag = true),
            FeatureAnnotation("dev.asl.tpm.name", "tpm", booleanFlag = false),
        )

        fun discover(
            context: Context,
            featureAnnotations: List<FeatureAnnotation> = DEFAULT_FEATURE_ANNOTATIONS,
        ): ContainerDriverRegistry {
            val appContext = context.applicationContext ?: context
            return ContainerDriverRegistry(
                fingerprintProvider = { ApkServiceLoader.splitFingerprint(appContext) },
                loader = { ApkServiceLoader.load(appContext, ContainerDriver::class.java) },
                featureAnnotations = featureAnnotations,
            )
        }

        private fun normalize(drivers: Iterable<ContainerDriver>): Map<String, ContainerDriver> {
            val ordered = LinkedHashMap<String, ContainerDriver>()
            for (driver in drivers.sortedBy { it.id }) {
                check(driver.id.isNotBlank()) { "ContainerDriver id must not be blank" }
                check(ordered.put(driver.id, driver) == null) {
                    "Duplicate ContainerDriver: ${driver.id}"
                }
            }
            return ordered
        }
    }
}
