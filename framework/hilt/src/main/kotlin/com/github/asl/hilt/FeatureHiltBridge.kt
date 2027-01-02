package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.ContextWrapper
import android.view.View
import androidx.fragment.app.Fragment
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewmodel.CreationExtras
import com.github.asl.foundation.split.SplitServiceCache
import dagger.hilt.EntryPoints
import dagger.hilt.android.components.ActivityComponent
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.components.FragmentComponent
import dagger.hilt.android.components.ServiceComponent
import dagger.hilt.android.components.ViewComponent
import dagger.hilt.android.components.ViewWithFragmentComponent
import dagger.hilt.android.internal.lifecycle.HiltViewModelFactory
import dagger.hilt.android.internal.managers.ViewComponentManager
import dagger.hilt.components.SingletonComponent
import dagger.hilt.internal.GeneratedComponentManager
import dagger.hilt.internal.GeneratedComponentManagerHolder

/**
 * Runtime dispatch bridge invoked by ASM-rewritten Split APK `Hilt_*` base classes,
 * `getDefaultViewModelProviderFactory()` hooks, and [FeatureEntryPoints].
 */
object FeatureHiltBridge {
    private val cache: SplitServiceCache<List<FeatureHiltContributor>> by lazy {
        SplitServiceCache.discover(
            service = FeatureHiltContributor::class.java,
            transform = { it },
        )
    }

    private val registry = FeatureComponentRegistry()

    private val unusedVmDelegate = object : ViewModelProvider.Factory {}

    /** Unified exact-class injection entry point for all 5 `@AndroidEntryPoint` target types. */
    // Invoked via ASM-rewritten Split APK Hilt bytecode (kept via consumer-rules.pro).
    @Suppress("unused")
    @JvmStatic
    fun inject(baseComponent: Any, target: Any, targetClass: Class<*>) {
        val matched = dispatchWithRefresh { contributor ->
            val componentClass = contributor.injectorComponent(targetClass)
                ?: return@dispatchWithRefresh null
            contributor to componentClass
        }
        check(matched != null) {
            "No FeatureHiltContributor registered for ${targetClass.name}"
        }
        val (contributor, componentClass) = matched
        val context = resolveContext(baseComponent, target)
        val splitComponent = registry.resolveComponent(contributor, componentClass, context)
        contributor.inject(splitComponent, target, targetClass)
    }

    /**
     * Wraps a Hilt `Activity` or `Fragment` [ViewModelProvider.Factory] so Split-owned
     * `@HiltViewModel` classes resolve through installed [FeatureHiltContributor]s without
     * eagerly building Split component graphs or hitting PackageManager IPC for Base/non-Hilt VMs.
     */
    // Invoked via ASM-rewritten Split APK Hilt bytecode (kept via consumer-rules.pro).
    @Suppress("unused")
    @JvmStatic
    fun wrapViewModelFactory(
        baseFactory: ViewModelProvider.Factory,
        owner: Any,
    ): ViewModelProvider.Factory {
        val (vmContext, baseViewModelKeys) = resolveViewModelContext(owner)
        return object : ViewModelProvider.Factory {
            override fun <T : ViewModel> create(modelClass: Class<T>, extras: CreationExtras): T =
                createViewModel(baseFactory, vmContext, baseViewModelKeys, modelClass, extras)

            override fun <T : ViewModel> create(modelClass: Class<T>): T = createViewModel(
                baseFactory,
                vmContext,
                baseViewModelKeys,
                modelClass,
                extras = null,
            )
        }
    }

    internal fun <T : Any> resolveApplicationEntryPoint(
        context: Context,
        entryPoint: Class<T>,
    ): T {
        val app = findApplication(context.applicationContext ?: context)
        val baseSingletonC = extractComponent(app, "Application")
        if (entryPoint.isInstance(baseSingletonC)) {
            return requireNotNull(entryPoint.cast(baseSingletonC))
        }
        val contributor = dispatchWithRefresh { candidate ->
            candidate.takeIf { it.ownsEntryPoint(SingletonComponent::class.java, entryPoint) }
        }
        check(contributor != null) {
            "No FeatureHiltContributor exposes SingletonComponent entry point ${entryPoint.name}"
        }
        val splitSingletonC = registry.getOrCreateSingleton(contributor, app, baseSingletonC)
        return requireNotNull(entryPoint.cast(splitSingletonC))
    }

    internal fun <T : Any> resolveActivityEntryPoint(activity: Activity, entryPoint: Class<T>): T {
        val baseActivityC = extractComponent(activity, "Activity")
        if (entryPoint.isInstance(baseActivityC)) {
            return requireNotNull(entryPoint.cast(baseActivityC))
        }
        val retainedEp = EntryPoints.get(baseActivityC, RetainedLifecycleEntryPoint::class.java)
        val baseRetainedC = retainedEp.activityRetainedComponent()
        if (entryPoint.isInstance(baseRetainedC)) {
            return requireNotNull(entryPoint.cast(baseRetainedC))
        }
        val matched = dispatchWithRefresh { candidate ->
            when {
                candidate.ownsEntryPoint(ActivityComponent::class.java, entryPoint) ->
                    candidate to ActivityComponent::class.java

                candidate.ownsEntryPoint(ActivityRetainedComponent::class.java, entryPoint) ->
                    candidate to ActivityRetainedComponent::class.java

                else -> null
            }
        }
        check(matched != null) {
            "No FeatureHiltContributor exposes Activity/ActivityRetained entry point " +
                entryPoint.name
        }
        val (contributor, componentClass) = matched
        val splitComponent = registry.resolveComponent(
            contributor,
            componentClass,
            buildActivityContext(activity, baseActivityC),
        )
        return requireNotNull(entryPoint.cast(splitComponent))
    }

    internal fun <T : Any> resolveFragmentEntryPoint(fragment: Fragment, entryPoint: Class<T>): T {
        val baseFragmentC = extractComponent(fragment, "Fragment")
        if (entryPoint.isInstance(baseFragmentC)) {
            return requireNotNull(entryPoint.cast(baseFragmentC))
        }
        val contributor = dispatchWithRefresh { candidate ->
            candidate.takeIf { it.ownsEntryPoint(FragmentComponent::class.java, entryPoint) }
        }
        check(contributor != null) {
            "No FeatureHiltContributor exposes FragmentComponent entry point ${entryPoint.name}"
        }
        val splitFragmentC = registry.getOrCreateFragment(
            contributor,
            buildFragmentContext(fragment, baseFragmentC),
        )
        return requireNotNull(entryPoint.cast(splitFragmentC))
    }

    internal fun <T : Any> resolveViewEntryPoint(view: View, entryPoint: Class<T>): T {
        val baseViewC = extractComponent(view, "View")
        if (entryPoint.isInstance(baseViewC)) {
            return requireNotNull(entryPoint.cast(baseViewC))
        }
        val context = buildViewContext(view, baseViewC)
        val tier = if (context.fragment != null) {
            ViewWithFragmentComponent::class.java
        } else {
            ViewComponent::class.java
        }
        val contributor = dispatchWithRefresh { candidate ->
            candidate.takeIf { it.ownsEntryPoint(tier, entryPoint) }
        }
        check(contributor != null) {
            "No FeatureHiltContributor exposes ${tier.simpleName} entry point ${entryPoint.name}"
        }
        val splitViewC = registry.resolveComponent(contributor, tier, context)
        return requireNotNull(entryPoint.cast(splitViewC))
    }

    internal fun <T : Any> resolveServiceEntryPoint(service: Service, entryPoint: Class<T>): T {
        val baseServiceC = extractComponent(service, "Service")
        if (entryPoint.isInstance(baseServiceC)) {
            return requireNotNull(entryPoint.cast(baseServiceC))
        }
        val contributor = dispatchWithRefresh { candidate ->
            candidate.takeIf { it.ownsEntryPoint(ServiceComponent::class.java, entryPoint) }
        }
        check(contributor != null) {
            "No FeatureHiltContributor exposes ServiceComponent entry point ${entryPoint.name}"
        }
        val splitServiceC = registry.getOrCreateService(
            contributor,
            buildServiceContext(service, baseServiceC),
        )
        return requireNotNull(entryPoint.cast(splitServiceC))
    }

    private fun <T : ViewModel> createViewModel(
        baseFactory: ViewModelProvider.Factory,
        vmContext: FeatureHiltViewModelContext,
        baseViewModelKeys: Map<Class<*>, Boolean>,
        modelClass: Class<T>,
        extras: CreationExtras?,
    ): T {
        // 1. Base-owned @HiltViewModel short-circuits with zero Split lookup or PM IPC.
        if (baseViewModelKeys.containsKey(modelClass)) {
            return invokeBaseFactory(baseFactory, modelClass, extras)
        }
        // 2. Static in-memory Split lookup without instantiating any Split Dagger component.
        val initial = cache.get(checkLive = false)
        findViewModelOwner(initial, modelClass)?.let { contributor ->
            return createSplitViewModel(contributor, vmContext, modelClass, extras)
        }
        // 3. Non-Hilt / AndroidX / Compose ViewModels succeed directly via baseFactory (zero IPC).
        val baseError = try {
            return invokeBaseFactory(baseFactory, modelClass, extras)
        } catch (error: RuntimeException) {
            error
        }
        // 4. Live PM refresh fallback only after baseFactory fails (hot-installed Split window).
        val refreshed = cache.get(checkLive = true)
        if (refreshed !== initial) {
            findViewModelOwner(refreshed, modelClass)?.let { contributor ->
                return createSplitViewModel(contributor, vmContext, modelClass, extras)
            }
        }
        throw baseError
    }

    private fun <T : ViewModel> invokeBaseFactory(
        baseFactory: ViewModelProvider.Factory,
        modelClass: Class<T>,
        extras: CreationExtras?,
    ): T = if (extras != null) {
        baseFactory.create(modelClass, extras)
    } else {
        baseFactory.create(modelClass)
    }

    private fun <T : ViewModel> createSplitViewModel(
        contributor: FeatureHiltContributor,
        vmContext: FeatureHiltViewModelContext,
        modelClass: Class<T>,
        extras: CreationExtras?,
    ): T {
        val retainedC = registry.getOrCreateRetained(contributor, vmContext)
        val factory = HiltViewModelFactory(
            contributor.viewModelKeys(retainedC),
            unusedVmDelegate,
            contributor.viewModelComponentBuilder(retainedC),
        )
        return if (extras != null) {
            factory.create(modelClass, extras)
        } else {
            factory.create(modelClass)
        }
    }

    private fun findViewModelOwner(
        contributors: List<FeatureHiltContributor>,
        modelClass: Class<out ViewModel>,
    ): FeatureHiltContributor? = contributors.firstOrNull { it.ownsViewModel(modelClass) }

    private inline fun <R : Any> dispatchWithRefresh(action: (FeatureHiltContributor) -> R?): R? {
        val initial = cache.get(checkLive = false)
        for (contributor in initial) {
            action(contributor)?.let { return it }
        }
        val refreshed = cache.get(checkLive = true)
        if (refreshed !== initial) {
            for (contributor in refreshed) {
                action(contributor)?.let { return it }
            }
        }
        return null
    }

    private fun resolveContext(baseComponent: Any, target: Any): FeatureHiltContext =
        when (target) {
            is Activity -> buildActivityContext(target, baseComponent)

            is Fragment -> buildFragmentContext(target, baseComponent)

            is View -> buildViewContext(target, baseComponent)

            is Service -> buildServiceContext(target, baseComponent)

            is BroadcastReceiver -> FeatureHiltContext(
                application = EntryPoints.get(
                    baseComponent,
                    ApplicationContextEntryPoint::class.java,
                ).application(),
                baseSingletonComponent = baseComponent,
            )

            else -> error("Unsupported @AndroidEntryPoint target type: ${target.javaClass.name}")
        }

    private fun buildServiceContext(service: Service, baseServiceC: Any): FeatureHiltContext {
        val app = requireNotNull(service.application) {
            "Service ${service.javaClass.name} has null Application"
        }
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = extractComponent(app, "Application"),
            baseServiceComponent = baseServiceC,
            service = service,
        )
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
        val retainedEp = EntryPoints.get(baseActivityC, RetainedLifecycleEntryPoint::class.java)
        return FeatureHiltContext(
            application = app,
            baseSingletonComponent = extractComponent(app, "Application"),
            retainedLifecycle = retainedEp.activityRetainedLifecycle(),
            baseActivityRetainedComponent = retainedEp.activityRetainedComponent(),
            baseActivityComponent = baseActivityC,
            baseFragmentComponent = baseFragmentC,
            baseViewComponent = baseViewC,
            baseViewWithFragmentComponent = baseViewWithFragmentC,
            activity = activity,
            fragment = fragment,
            view = view,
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
    ): Pair<FeatureHiltViewModelContext, Map<Class<*>, Boolean>> {
        val activity = when (owner) {
            is Activity -> owner
            is Fragment -> owner.requireActivity()
            else -> error("Unsupported ViewModelProvider.Factory owner: ${owner.javaClass.name}")
        }
        val baseActivityC = extractComponent(activity, "host Activity")
        val app = requireNotNull(activity.application) {
            "ViewModel owner Activity ${activity.javaClass.name} has null Application"
        }
        val retainedEp = EntryPoints.get(baseActivityC, RetainedLifecycleEntryPoint::class.java)
        val vmContext = FeatureHiltViewModelContext(
            application = app,
            baseSingletonComponent = extractComponent(app, "Application"),
            retainedLifecycle = retainedEp.activityRetainedLifecycle(),
            baseActivityRetainedComponent = retainedEp.activityRetainedComponent(),
        )
        return vmContext to retainedEp.baseViewModelKeys()
    }

    private fun extractComponent(holder: Any, label: String): Any {
        val manager = holder as? GeneratedComponentManager<*>
            ?: error("$label ${holder.javaClass.name} does not implement GeneratedComponentManager")
        return requireNotNull(manager.generatedComponent()) {
            "$label ${holder.javaClass.name} returned null generatedComponent()"
        }
    }

    private fun findApplication(context: Context): Application {
        var current: Context? = context
        while (current is ContextWrapper) {
            if (current is Application) return current
            current = current.baseContext
        }
        error("Could not locate Application from context ${context.javaClass.name}")
    }
}
