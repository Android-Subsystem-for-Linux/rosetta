package com.github.asl.foundation.split

import android.app.Activity
import android.app.AppComponentFactory
import android.app.Application
import android.content.Intent

/**
 * Generic [AppComponentFactory] dispatching [Activity] instantiation through [ActivityOverride]
 * SPI providers discovered via [SplitServiceCache]. Non-UI processes that never start Activities
 * incur zero SPI discovery cost.
 */
open class SplitComponentFactory : AppComponentFactory() {
    private val cacheLock = Any()

    @Volatile
    internal var application: Application? = null

    @Volatile
    private var overridesCache: SplitServiceCache<List<ActivityOverride>>? = null

    override fun instantiateApplication(cl: ClassLoader, className: String): Application =
        super.instantiateApplication(cl, className).also { app ->
            application = app
        }

    override fun instantiateActivity(
        cl: ClassLoader,
        className: String,
        intent: Intent?,
    ): Activity = application?.let { dispatchOverride(it, className, intent) }
        ?: super.instantiateActivity(cl, className, intent)

    internal fun dispatchOverride(
        app: Application,
        className: String,
        intent: Intent?,
    ): Activity? {
        val cache = resolveOverrides(app)
        val initial = cache.get(checkLive = false)
        for (override in initial) {
            override.instantiate(className, intent)?.let { return it }
        }
        val refreshed = cache.get(checkLive = true)
        if (refreshed !== initial) {
            for (override in refreshed) {
                override.instantiate(className, intent)?.let { return it }
            }
        }
        return null
    }

    private fun resolveOverrides(app: Application): SplitServiceCache<List<ActivityOverride>> {
        overridesCache?.let { return it }
        return synchronized(cacheLock) {
            overridesCache ?: createOverridesCache(app).also { overridesCache = it }
        }
    }

    protected open fun createOverridesCache(
        app: Application,
    ): SplitServiceCache<List<ActivityOverride>> = SplitServiceCache.discover(
        context = app,
        service = ActivityOverride::class.java,
        transform = ::sortOverrides,
    )

    internal companion object {
        fun sortOverrides(overrides: List<ActivityOverride>): List<ActivityOverride> =
            overrides.sortedWith(
                compareByDescending<ActivityOverride> { it.priority }
                    .thenBy { it.javaClass.name },
            )
    }
}
