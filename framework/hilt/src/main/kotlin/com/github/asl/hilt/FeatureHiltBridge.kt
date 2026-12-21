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
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.foundation.split.SplitServiceCache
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
 */
object FeatureHiltBridge {
    private val lock = Any()

    @Volatile
    private var cache: SplitServiceCache<List<FeatureHiltContributor>>? = null

    @Volatile
    private var testCacheFactory: ((Context) -> SplitServiceCache<List<FeatureHiltContributor>>)? =
        null

    private val retainedComponentManagerField: Field? by lazy {
        try {
            ActivityComponentManager::class.java
                .getDeclaredField("activityRetainedComponentManager")
                .apply { isAccessible = true }
        } catch (_: NoSuchFieldException) {
            null
        }
    }

    /** Unified injection entry point for all 5 `@AndroidEntryPoint` target types. */
    @JvmStatic
    fun inject(baseComponent: Any, target: Any) {
        val context = resolveContext(baseComponent, target)
        val handled = dispatchWithRefresh(context.application) { contributor ->
            contributor.inject(context, target).takeIf { it }
        }
        check(handled != null) {
            "No FeatureHiltContributor registered for ${target.javaClass.name}"
        }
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
                val created = dispatchWithRefresh(vmContext.application) { contributor ->
                    contributor.createViewModel(vmContext, modelClass, extras)
                }
                return if (created != null) {
                    requireNotNull(modelClass.cast(created))
                } else {
                    baseFactory.create(modelClass, extras)
                }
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
            testCacheFactory = { appContext ->
                SplitServiceCache.dynamic(
                    inMemoryFingerprint = { inMemoryFingerprint(appContext) },
                    liveFingerprint = { liveFingerprint(appContext) },
                    loader = { loader(appContext) },
                )
            }
            cache = null
        }
    }

    internal fun resetForTest() {
        synchronized(lock) {
            testCacheFactory = null
            cache = null
        }
    }

    private inline fun <R : Any> dispatchWithRefresh(
        application: Application,
        action: (FeatureHiltContributor) -> R?,
    ): R? {
        val activeCache = resolveCache(application)
        val initial = activeCache.get(checkLive = false)
        for (contributor in initial) {
            action(contributor)?.let { return it }
        }
        val refreshed = activeCache.get(checkLive = true)
        if (refreshed !== initial) {
            for (contributor in refreshed) {
                action(contributor)?.let { return it }
            }
        }
        return null
    }

    private fun resolveCache(
        application: Application,
    ): SplitServiceCache<List<FeatureHiltContributor>> {
        cache?.let { return it }
        return synchronized(lock) {
            cache ?: run {
                val appContext = application.applicationContext ?: application
                val created = testCacheFactory?.invoke(appContext) ?: SplitServiceCache.discover(
                    context = appContext,
                    service = FeatureHiltContributor::class.java,
                    transform = { it },
                )
                cache = created
                created
            }
        }
    }

    private fun resolveContext(baseComponent: Any, target: Any): FeatureHiltContext =
        when (target) {
            is Activity -> buildActivityContext(target, baseComponent)

            is Fragment -> buildFragmentContext(target, baseComponent)

            is View -> buildViewContext(target, baseComponent)

            is Service -> {
                val app = requireNotNull(target.application) {
                    "Service ${target.javaClass.name} has null Application"
                }
                FeatureHiltContext(
                    application = app,
                    baseSingletonComponent = extractComponent(app, "Application"),
                    baseServiceComponent = baseComponent,
                    service = target,
                )
            }

            is BroadcastReceiver -> FeatureHiltContext(
                application = EntryPoints.get(
                    baseComponent,
                    ApplicationContextEntryPoint::class.java,
                ).application(),
                baseSingletonComponent = baseComponent,
            )

            else -> error("Unsupported @AndroidEntryPoint target type: ${target.javaClass.name}")
        }

    private fun buildActivityContext(
        activity: Activity,
        baseActivityC: Any,
        fragment: Fragment? = null,
        baseFragmentC: Any? = null,
        view: View? = null,
        baseViewC: Any? = null,
        baseViewWithFragmentC: Any? = null,
    ): FeatureHiltContext {
        val app = requireNotNull(activity.application) {
            "Activity ${activity.javaClass.name} has null Application"
        }
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = extractComponent(app, "Application"),
            retainedLifecycle = extractRetainedLifecycle(baseActivityC),
            baseActivityComponent = baseActivityC,
            baseFragmentComponent = baseFragmentC,
            baseViewComponent = baseViewC,
            baseViewWithFragmentComponent = baseViewWithFragmentC,
            activity = activity,
            fragment = fragment,
            view = view,
            baseActivityRetainedComponentProvider = {
                extractBaseActivityRetainedComponent(activity, baseActivityC)
            },
        )
    }

    private fun buildFragmentContext(
        fragment: Fragment,
        baseFragmentC: Any,
        view: View? = null,
        baseViewWithFragmentC: Any? = null,
    ): FeatureHiltContext {
        val hostActivity = fragment.requireActivity()
        return buildActivityContext(
            activity = hostActivity,
            baseActivityC = extractComponent(hostActivity, "host Activity"),
            fragment = fragment,
            baseFragmentC = baseFragmentC,
            view = view,
            baseViewWithFragmentC = baseViewWithFragmentC,
        )
    }

    private fun buildViewContext(view: View, baseViewComponent: Any): FeatureHiltContext {
        val holder = view as? GeneratedComponentManagerHolder ?: error(
            "View ${view.javaClass.name} does not implement GeneratedComponentManagerHolder",
        )
        val viewComponentManager = holder.componentManager() as? ViewComponentManager ?: error(
            "View ${view.javaClass.name} componentManager is not a ViewComponentManager",
        )
        val parent = viewComponentManager.maybeGetParentComponentManager() ?: error(
            "View ${view.javaClass.name} has no Hilt parent component manager",
        )
        return when (parent) {
            is Fragment -> buildFragmentContext(
                fragment = parent,
                baseFragmentC = extractComponent(parent, "host Fragment"),
                view = view,
                baseViewWithFragmentC = baseViewComponent,
            )

            is Activity -> buildActivityContext(
                activity = parent,
                baseActivityC = extractComponent(parent, "host Activity"),
                view = view,
                baseViewC = baseViewComponent,
            )

            else -> error(
                "Unsupported Hilt parent component manager ${parent.javaClass.name} " +
                    "for View ${view.javaClass.name}",
            )
        }
    }

    private fun resolveViewModelContext(
        owner: Any,
        baseComponent: Any,
    ): FeatureHiltViewModelContext {
        val (activity, baseActivityC) = when (owner) {
            is Activity -> owner to baseComponent

            is Fragment -> {
                val host = owner.requireActivity()
                host to extractComponent(host, "host Activity")
            }

            else -> error("Unsupported ViewModelProvider.Factory owner: ${owner.javaClass.name}")
        }
        val app = requireNotNull(activity.application) {
            "ViewModel owner Activity ${activity.javaClass.name} has null Application"
        }
        return FeatureHiltViewModelContext(
            application = app,
            baseSingletonComponent = extractComponent(app, "Application"),
            retainedLifecycle = extractRetainedLifecycle(baseActivityC),
            baseActivityRetainedComponentProvider = {
                extractBaseActivityRetainedComponent(activity, baseActivityC)
            },
        )
    }

    private fun extractComponent(holder: Any, label: String): Any {
        val manager = holder as? GeneratedComponentManager<*>
            ?: error("$label ${holder.javaClass.name} does not implement GeneratedComponentManager")
        return requireNotNull(manager.generatedComponent()) {
            "$label ${holder.javaClass.name} returned null generatedComponent()"
        }
    }

    private fun extractRetainedLifecycle(baseActivityC: Any): ActivityRetainedLifecycle =
        EntryPoints.get(baseActivityC, RetainedLifecycleEntryPoint::class.java)
            .activityRetainedLifecycle()

    private fun extractBaseActivityRetainedComponent(activity: Activity, baseActivityC: Any): Any? {
        if (baseActivityC is ActivityRetainedComponent) return baseActivityC
        val holder = activity as? GeneratedComponentManagerHolder ?: return null
        val activityManager = holder.componentManager() as? ActivityComponentManager ?: return null
        val retainedManager = retainedComponentManagerField?.get(activityManager)
            as? GeneratedComponentManager<*>
            ?: return null
        return retainedManager.generatedComponent()
    }
}
