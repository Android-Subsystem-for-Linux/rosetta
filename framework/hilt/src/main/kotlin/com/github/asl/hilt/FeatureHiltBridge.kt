package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.view.View
import androidx.fragment.app.Fragment
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewmodel.CreationExtras
import com.github.asl.foundation.ApkServiceLoader
import dagger.hilt.EntryPoints
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.internal.managers.ActivityComponentManager
import dagger.hilt.android.internal.managers.ViewComponentManager
import dagger.hilt.internal.GeneratedComponentManager
import dagger.hilt.internal.GeneratedComponentManagerHolder
import java.lang.reflect.Field

/**
 * Runtime dispatch bridge invoked by ASM-rewritten Split APK `Hilt_*` base classes and
 * `getDefaultViewModelProviderFactory()` hooks.
 *
 * Discovers [FeatureHiltContributor] SPI implementations via [ApkServiceLoader] with an in-memory
 * split fingerprint check on the hot path and live PackageManager refresh on cache misses so
 * dynamically installed Split APKs take effect without process restart.
 */
object FeatureHiltBridge {
    private class Snapshot(
        val inMemoryFingerprint: String,
        val liveFingerprint: String,
        val contributors: List<FeatureHiltContributor>,
    )

    private val lock = Any()

    @Volatile
    private var snapshot: Snapshot? = null

    @Volatile
    private var inMemoryFingerprintProvider: (Context) -> String =
        ApkServiceLoader::inMemorySplitFingerprint

    @Volatile
    private var liveFingerprintProvider: (Context) -> String =
        ApkServiceLoader::splitFingerprint

    @Volatile
    private var contributorLoader: (Context) -> List<FeatureHiltContributor> = { context ->
        ApkServiceLoader.load(context, FeatureHiltContributor::class.java)
    }

    private val retainedComponentManagerField: Field? by lazy {
        try {
            ActivityComponentManager::class.java
                .getDeclaredField("activityRetainedComponentManager")
                .apply { isAccessible = true }
        } catch (_: NoSuchFieldException) {
            null
        }
    }

    /**
     * Unified injection entry point for all 5 `@AndroidEntryPoint` target types (`Activity`,
     * `Fragment`, `View`, `Service`, `BroadcastReceiver`).
     */
    @JvmStatic
    fun inject(baseComponent: Any, target: Any) {
        val context = resolveContext(baseComponent, target)
        val current = currentSnapshot(context.application, checkLive = false)
        for (contributor in current.contributors) {
            if (contributor.inject(context, target)) return
        }
        val refreshed = currentSnapshot(context.application, checkLive = true)
        if (refreshed !== current) {
            for (contributor in refreshed.contributors) {
                if (contributor.inject(context, target)) return
            }
        }
        error("No FeatureHiltContributor registered for ${target.javaClass.name}")
    }

    /**
     * Wraps a Hilt `Activity` or `Fragment` [ViewModelProvider.Factory] so Split-owned
     * `@HiltViewModel` classes resolve through installed [FeatureHiltContributor]s before falling
     * back to [baseFactory].
     */
    @JvmStatic
    fun wrapViewModelFactory(
        baseFactory: ViewModelProvider.Factory,
        owner: Any,
        baseComponent: Any,
    ): ViewModelProvider.Factory {
        val vmContext = resolveViewModelContext(owner, baseComponent)
        return object : ViewModelProvider.Factory {
            override fun <T : ViewModel> create(modelClass: Class<T>, extras: CreationExtras): T {
                val current = currentSnapshot(vmContext.application, checkLive = false)
                for (contributor in current.contributors) {
                    val created = contributor.createViewModel(vmContext, modelClass, extras)
                    if (created != null) {
                        return requireNotNull(modelClass.cast(created))
                    }
                }
                val refreshed = currentSnapshot(vmContext.application, checkLive = true)
                if (refreshed !== current) {
                    for (contributor in refreshed.contributors) {
                        val created = contributor.createViewModel(vmContext, modelClass, extras)
                        if (created != null) {
                            return requireNotNull(modelClass.cast(created))
                        }
                    }
                }
                return baseFactory.create(modelClass, extras)
            }

            override fun <T : ViewModel> create(modelClass: Class<T>): T =
                create(modelClass, CreationExtras.Empty)
        }
    }

    internal fun configureForTest(
        inMemoryFingerprint: (Context) -> String = ApkServiceLoader::inMemorySplitFingerprint,
        liveFingerprint: (Context) -> String = ApkServiceLoader::splitFingerprint,
        loader: (Context) -> List<FeatureHiltContributor> = { context ->
            ApkServiceLoader.load(context, FeatureHiltContributor::class.java)
        },
    ) {
        synchronized(lock) {
            inMemoryFingerprintProvider = inMemoryFingerprint
            liveFingerprintProvider = liveFingerprint
            contributorLoader = loader
            snapshot = null
        }
    }

    internal fun resetForTest() {
        configureForTest()
    }

    private fun resolveContext(baseComponent: Any, target: Any): FeatureHiltContext =
        when (target) {
            is Activity -> buildActivityContext(target, baseComponent)
            is Fragment -> buildFragmentContext(target, baseComponent)
            is View -> buildViewContext(target, baseComponent)
            is Service -> buildServiceContext(target, baseComponent)
            is BroadcastReceiver -> buildBroadcastReceiverContext(baseComponent)
            else -> error("Unsupported @AndroidEntryPoint target type: ${target.javaClass.name}")
        }

    private fun buildActivityContext(activity: Activity, baseActivityC: Any): FeatureHiltContext {
        val app = requireNotNull(activity.application) {
            "Activity ${activity.javaClass.name} has null Application"
        }
        val baseSingletonC = extractGeneratedComponent(app, "Application ${app.javaClass.name}")
        val retainedLifecycle = extractRetainedLifecycle(baseActivityC)
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityComponent = baseActivityC,
            activity = activity,
            baseActivityRetainedComponentProvider = {
                extractBaseActivityRetainedComponent(activity, baseActivityC)
            },
        )
    }

    private fun buildFragmentContext(fragment: Fragment, baseFragmentC: Any): FeatureHiltContext {
        val hostActivity = fragment.requireActivity()
        val app = requireNotNull(hostActivity.application) {
            "Fragment ${fragment.javaClass.name} host Activity ${hostActivity.javaClass.name} has null Application"
        }
        val baseSingletonC = extractGeneratedComponent(app, "Application ${app.javaClass.name}")
        val baseActivityC = extractGeneratedComponent(
            hostActivity,
            "host Activity ${hostActivity.javaClass.name}",
        )
        val retainedLifecycle = extractRetainedLifecycle(baseActivityC)
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityComponent = baseActivityC,
            baseFragmentComponent = baseFragmentC,
            activity = hostActivity,
            fragment = fragment,
            baseActivityRetainedComponentProvider = {
                extractBaseActivityRetainedComponent(hostActivity, baseActivityC)
            },
        )
    }

    private fun buildViewContext(view: View, baseViewComponent: Any): FeatureHiltContext {
        val holder = view as? GeneratedComponentManagerHolder ?: error(
            "View ${view.javaClass.name} does not implement GeneratedComponentManagerHolder",
        )
        val viewComponentManager = holder.componentManager() as? ViewComponentManager ?: error(
            "View ${view.javaClass.name} componentManager is not a ViewComponentManager",
        )
        val parentManager = viewComponentManager.maybeGetParentComponentManager() ?: error(
            "View ${view.javaClass.name} has no Hilt parent component manager",
        )
        return when (parentManager) {
            is Fragment -> {
                val baseFragmentC = extractGeneratedComponent(
                    parentManager,
                    "host Fragment ${parentManager.javaClass.name}",
                )
                val fragmentContext = buildFragmentContext(parentManager, baseFragmentC)
                FeatureHiltContext(
                    application = fragmentContext.application,
                    baseSingletonComponent = fragmentContext.baseSingletonComponent,
                    retainedLifecycle = fragmentContext.retainedLifecycle,
                    baseActivityComponent = fragmentContext.baseActivityComponent,
                    baseFragmentComponent = fragmentContext.baseFragmentComponent,
                    baseViewWithFragmentComponent = baseViewComponent,
                    activity = fragmentContext.activity,
                    fragment = fragmentContext.fragment,
                    view = view,
                    baseActivityRetainedComponentProvider = {
                        fragmentContext.requireBaseActivityRetainedComponent()
                    },
                )
            }

            is Activity -> {
                val baseActivityC = extractGeneratedComponent(
                    parentManager,
                    "host Activity ${parentManager.javaClass.name}",
                )
                val activityContext = buildActivityContext(parentManager, baseActivityC)
                FeatureHiltContext(
                    application = activityContext.application,
                    baseSingletonComponent = activityContext.baseSingletonComponent,
                    retainedLifecycle = activityContext.retainedLifecycle,
                    baseActivityComponent = activityContext.baseActivityComponent,
                    baseViewComponent = baseViewComponent,
                    activity = activityContext.activity,
                    view = view,
                    baseActivityRetainedComponentProvider = {
                        activityContext.requireBaseActivityRetainedComponent()
                    },
                )
            }

            else -> error(
                "Unsupported Hilt parent component manager ${parentManager.javaClass.name} " +
                    "for View ${view.javaClass.name}",
            )
        }
    }

    private fun buildServiceContext(service: Service, baseServiceC: Any): FeatureHiltContext {
        val app = requireNotNull(service.application) {
            "Service ${service.javaClass.name} has null Application"
        }
        val baseSingletonC = extractGeneratedComponent(app, "Application ${app.javaClass.name}")
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            baseServiceComponent = baseServiceC,
            service = service,
        )
    }

    private fun buildBroadcastReceiverContext(baseSingletonC: Any): FeatureHiltContext {
        val app = EntryPoints.get(baseSingletonC, ApplicationContextEntryPoint::class.java)
            .application()
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
        )
    }

    private fun resolveViewModelContext(
        owner: Any,
        baseComponent: Any,
    ): FeatureHiltViewModelContext {
        val activity: Activity
        val baseActivityC: Any
        when (owner) {
            is Activity -> {
                activity = owner
                baseActivityC = baseComponent
            }

            is Fragment -> {
                activity = owner.requireActivity()
                baseActivityC = extractGeneratedComponent(
                    activity,
                    "host Activity ${activity.javaClass.name}",
                )
            }

            else -> error("Unsupported ViewModelProvider.Factory owner: ${owner.javaClass.name}")
        }
        val app = requireNotNull(activity.application) {
            "ViewModel owner Activity ${activity.javaClass.name} has null Application"
        }
        val baseSingletonC = extractGeneratedComponent(app, "Application ${app.javaClass.name}")
        val retainedLifecycle = extractRetainedLifecycle(baseActivityC)
        return FeatureHiltViewModelContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponentProvider = {
                extractBaseActivityRetainedComponent(activity, baseActivityC)
            },
        )
    }

    private fun extractGeneratedComponent(holder: Any, label: String): Any {
        val manager = holder as? GeneratedComponentManager<*>
            ?: error("$label does not implement GeneratedComponentManager")
        return requireNotNull(manager.generatedComponent()) {
            "$label returned null generatedComponent()"
        }
    }

    private fun extractRetainedLifecycle(baseActivityC: Any): ActivityRetainedLifecycle =
        EntryPoints.get(baseActivityC, RetainedLifecycleEntryPoint::class.java)
            .activityRetainedLifecycle()

    private fun extractBaseActivityRetainedComponent(activity: Activity, baseActivityC: Any): Any? {
        if (baseActivityC is ActivityRetainedComponent) {
            return baseActivityC
        }
        val holder = activity as? GeneratedComponentManagerHolder ?: return null
        val activityManager = holder.componentManager() as? ActivityComponentManager ?: return null
        val field = retainedComponentManagerField ?: return null
        val retainedManager = field.get(activityManager) as? GeneratedComponentManager<*>
            ?: return null
        return retainedManager.generatedComponent()
    }

    private fun currentSnapshot(application: Application, checkLive: Boolean): Snapshot {
        val appContext = application.applicationContext ?: application
        val memFp = inMemoryFingerprintProvider(appContext)
        val current = snapshot
        if (current != null && !checkLive && current.inMemoryFingerprint == memFp) {
            return current
        }
        val liveFp = if (current == null || checkLive || current.inMemoryFingerprint != memFp) {
            liveFingerprintProvider(appContext)
        } else {
            current.liveFingerprint
        }
        if (current != null &&
            current.inMemoryFingerprint == memFp &&
            current.liveFingerprint == liveFp
        ) {
            return current
        }
        return synchronized(lock) {
            val latest = snapshot
            if (latest != null &&
                latest.inMemoryFingerprint == memFp &&
                latest.liveFingerprint == liveFp
            ) {
                latest
            } else {
                val updated = Snapshot(
                    inMemoryFingerprint = memFp,
                    liveFingerprint = liveFp,
                    contributors = contributorLoader(appContext),
                )
                snapshot = updated
                updated
            }
        }
    }
}
