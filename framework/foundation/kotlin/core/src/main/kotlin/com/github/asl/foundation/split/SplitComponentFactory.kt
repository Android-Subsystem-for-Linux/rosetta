package com.github.asl.foundation.split

import android.app.Activity
import android.app.AppComponentFactory
import android.app.Service
import android.content.Intent

/**
 * Generic [AppComponentFactory] dispatching [Activity] and [Service] instantiation through
 * [ActivityOverride] / [ServiceOverride] SPI providers discovered via [SplitServiceCache]. Each
 * cache is lazily initialized on first use so UI-only or Service-only processes pay zero unrelated
 * SPI discovery cost.
 */
open class SplitComponentFactory : AppComponentFactory() {
    private val activityCacheLock = Any()
    private val serviceCacheLock = Any()

    @Volatile
    private var overridesCache: SplitServiceCache<List<ActivityOverride>>? = null

    @Volatile
    private var serviceOverridesCache: SplitServiceCache<List<ServiceOverride>>? = null

    override fun instantiateActivity(
        cl: ClassLoader,
        className: String,
        intent: Intent?,
    ): Activity = dispatchOverride(className, intent)
        ?: super.instantiateActivity(cl, className, intent)

    override fun instantiateService(cl: ClassLoader, className: String, intent: Intent?): Service =
        dispatchServiceOverride(className, intent)
            ?: super.instantiateService(cl, className, intent)

    internal fun dispatchOverride(className: String, intent: Intent?): Activity? =
        dispatchCached(resolveOverrides()) { it.instantiate(className, intent) }

    internal fun dispatchServiceOverride(className: String, intent: Intent?): Service? =
        dispatchCached(resolveServiceOverrides()) { it.instantiate(className, intent) }

    private inline fun <T, R> dispatchCached(
        cache: SplitServiceCache<List<T>>,
        invoke: (T) -> R?,
    ): R? {
        val initial = cache.get(checkLive = false)
        for (override in initial) {
            invoke(override)?.let { return it }
        }
        val refreshed = cache.get(checkLive = true)
        if (refreshed !== initial) {
            for (override in refreshed) {
                invoke(override)?.let { return it }
            }
        }
        return null
    }

    private fun resolveOverrides(): SplitServiceCache<List<ActivityOverride>> {
        overridesCache?.let { return it }
        return synchronized(activityCacheLock) {
            overridesCache ?: createOverridesCache().also { overridesCache = it }
        }
    }

    private fun resolveServiceOverrides(): SplitServiceCache<List<ServiceOverride>> {
        serviceOverridesCache?.let { return it }
        return synchronized(serviceCacheLock) {
            serviceOverridesCache ?: createServiceOverridesCache().also {
                serviceOverridesCache = it
            }
        }
    }

    protected open fun createOverridesCache(): SplitServiceCache<List<ActivityOverride>> =
        SplitServiceCache.discover(
            service = ActivityOverride::class.java,
            transform = ::sortOverrides,
        )

    protected open fun createServiceOverridesCache(): SplitServiceCache<List<ServiceOverride>> =
        SplitServiceCache.discover(
            service = ServiceOverride::class.java,
            transform = ::sortServiceOverrides,
        )

    internal companion object {
        fun sortOverrides(overrides: List<ActivityOverride>): List<ActivityOverride> =
            overrides.sortedWith(
                compareByDescending<ActivityOverride> { it.priority }
                    .thenBy { it.javaClass.name },
            )

        fun sortServiceOverrides(overrides: List<ServiceOverride>): List<ServiceOverride> =
            overrides.sortedWith(
                compareByDescending<ServiceOverride> { it.priority }
                    .thenBy { it.javaClass.name },
            )
    }
}
