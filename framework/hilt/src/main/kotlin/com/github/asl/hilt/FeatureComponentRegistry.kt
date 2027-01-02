package com.github.asl.hilt

import android.app.Application
import android.os.Handler
import android.os.Looper
import android.view.View
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityComponent
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.components.FragmentComponent
import dagger.hilt.android.components.ServiceComponent
import dagger.hilt.android.components.ViewComponent
import dagger.hilt.android.components.ViewWithFragmentComponent
import dagger.hilt.components.SingletonComponent
import java.util.concurrent.ConcurrentHashMap

/**
 * Centralized lifecycle-bound component store shared across all stateless [FeatureHiltContributor]
 * instances.
 *
 * Separating component instances from SPI contributor objects guarantees that hot-installing a new
 * Split APK (which refreshes the SPI list) never duplicates `@Singleton`,
 * `@ActivityRetainedScoped`, `@ActivityScoped`, or `@FragmentScoped` graphs for loaded Splits.
 */
internal class FeatureComponentRegistry {
    private class ScopeBucket {
        private val components = ConcurrentHashMap<Class<out FeatureHiltContributor>, Any>()

        fun getOrCreate(
            contributorClass: Class<out FeatureHiltContributor>,
            factory: () -> Any,
        ): Any = components.computeIfAbsent(contributorClass) { factory() }
    }

    private val singletonScopes = ConcurrentHashMap<Any, ScopeBucket>()
    private val retainedScopes = ConcurrentHashMap<ActivityRetainedLifecycle, ScopeBucket>()
    private val activityScopes = ConcurrentHashMap<Any, ScopeBucket>()
    private val fragmentScopes = ConcurrentHashMap<Any, ScopeBucket>()
    private val serviceScopes = ConcurrentHashMap<Any, ScopeBucket>()
    private val viewTagLock = Any()

    fun resolveComponent(
        contributor: FeatureHiltContributor,
        componentClass: Class<*>,
        context: FeatureHiltContext,
    ): Any = when (componentClass) {
        SingletonComponent::class.java -> getOrCreateSingleton(
            contributor,
            context.application,
            context.baseSingletonComponent,
        )

        ActivityRetainedComponent::class.java -> getOrCreateRetained(
            contributor,
            context.toViewModelContext(),
        )

        ActivityComponent::class.java -> getOrCreateActivity(contributor, context)

        FragmentComponent::class.java -> getOrCreateFragment(contributor, context)

        ViewComponent::class.java -> getOrCreateView(contributor, context)

        ViewWithFragmentComponent::class.java -> getOrCreateViewWithFragment(contributor, context)

        ServiceComponent::class.java -> getOrCreateService(contributor, context)

        else -> error("Unsupported Hilt component tier: ${componentClass.name}")
    }

    fun getOrCreateSingleton(
        contributor: FeatureHiltContributor,
        application: Application,
        baseSingletonComponent: Any,
    ): Any {
        val bucket = singletonScopes.computeIfAbsent(baseSingletonComponent) { ScopeBucket() }
        return bucket.getOrCreate(contributor.javaClass) {
            contributor.createSingletonComponent(application, baseSingletonComponent)
        }
    }

    fun getOrCreateRetained(
        contributor: FeatureHiltContributor,
        context: FeatureHiltViewModelContext,
    ): Any {
        val bucket = getOrCreateRetainedBucket(context.retainedLifecycle)
        return bucket.getOrCreate(contributor.javaClass) {
            val singletonC = getOrCreateSingleton(
                contributor,
                context.application,
                context.baseSingletonComponent,
            )
            contributor.createActivityRetainedComponent(singletonC, context)
        }
    }

    fun getOrCreateActivity(
        contributor: FeatureHiltContributor,
        context: FeatureHiltContext,
    ): Any {
        val baseActivityC = requireNotNull(context.baseActivityComponent) {
            "Base ActivityComponent is required for ActivityComponent"
        }
        val activity = requireNotNull(context.activity) {
            "Activity is required for ActivityComponent"
        }
        val lifecycleOwner = requireNotNull(activity as? LifecycleOwner) {
            "Hilt Activity ${activity.javaClass.name} must implement LifecycleOwner"
        }
        val bucket = getOrCreateLifecycleBucket(
            activityScopes,
            baseActivityC,
            lifecycleOwner.lifecycle,
        )
        return bucket.getOrCreate(contributor.javaClass) {
            val retainedC = getOrCreateRetained(contributor, context.toViewModelContext())
            contributor.createActivityComponent(retainedC, context)
        }
    }

    fun getOrCreateFragment(
        contributor: FeatureHiltContributor,
        context: FeatureHiltContext,
    ): Any {
        val baseFragmentC = requireNotNull(context.baseFragmentComponent) {
            "Base FragmentComponent is required for FragmentComponent"
        }
        val fragment = requireNotNull(context.fragment) {
            "Fragment is required for FragmentComponent"
        }
        val bucket = getOrCreateLifecycleBucket(
            fragmentScopes,
            baseFragmentC,
            fragment.lifecycle,
        )
        return bucket.getOrCreate(contributor.javaClass) {
            val activityC = getOrCreateActivity(contributor, context)
            contributor.createFragmentComponent(activityC, context)
        }
    }

    fun getOrCreateView(contributor: FeatureHiltContributor, context: FeatureHiltContext): Any {
        val view = requireNotNull(context.view) { "View is required for ViewComponent" }
        val bucket = getOrCreateViewBucket(view)
        return bucket.getOrCreate(contributor.javaClass) {
            val activityC = getOrCreateActivity(contributor, context)
            contributor.createViewComponent(activityC, context)
        }
    }

    fun getOrCreateViewWithFragment(
        contributor: FeatureHiltContributor,
        context: FeatureHiltContext,
    ): Any {
        val view = requireNotNull(context.view) {
            "View is required for ViewWithFragmentComponent"
        }
        val bucket = getOrCreateViewBucket(view)
        return bucket.getOrCreate(contributor.javaClass) {
            val fragmentC = getOrCreateFragment(contributor, context)
            contributor.createViewWithFragmentComponent(fragmentC, context)
        }
    }

    fun getOrCreateService(contributor: FeatureHiltContributor, context: FeatureHiltContext): Any {
        val service = requireNotNull(context.service) { "Service is required for ServiceComponent" }
        val baseServiceC = requireNotNull(context.baseServiceComponent) {
            "Base ServiceComponent is required for ServiceComponent"
        }
        val singletonC = getOrCreateSingleton(
            contributor,
            context.application,
            context.baseSingletonComponent,
        )
        val lifecycleOwner = service as? LifecycleOwner
            ?: return contributor.createServiceComponent(singletonC, context)
        val bucket = getOrCreateLifecycleBucket(
            serviceScopes,
            baseServiceC,
            lifecycleOwner.lifecycle,
        )
        return bucket.getOrCreate(contributor.javaClass) {
            contributor.createServiceComponent(singletonC, context)
        }
    }

    private fun getOrCreateRetainedBucket(lifecycle: ActivityRetainedLifecycle): ScopeBucket {
        var created = false
        val bucket = retainedScopes.computeIfAbsent(lifecycle) {
            created = true
            ScopeBucket()
        }
        if (created) {
            bindRetainedEviction(lifecycle, bucket)
        }
        return bucket
    }

    private fun bindRetainedEviction(lifecycle: ActivityRetainedLifecycle, bucket: ScopeBucket) {
        val mainLooper = Looper.getMainLooper()
        if (Looper.myLooper() === mainLooper) {
            try {
                lifecycle.addOnClearedListener { retainedScopes.remove(lifecycle, bucket) }
            } catch (error: Throwable) {
                retainedScopes.remove(lifecycle, bucket)
                throw error
            }
            return
        }
        val posted = Handler(mainLooper).post {
            try {
                lifecycle.addOnClearedListener { retainedScopes.remove(lifecycle, bucket) }
            } catch (_: IllegalStateException) {
                // RetainedLifecycleImpl already dispatched onCleared() before main registration.
                retainedScopes.remove(lifecycle, bucket)
            }
        }
        if (!posted) {
            retainedScopes.remove(lifecycle, bucket)
        }
    }

    private fun getOrCreateLifecycleBucket(
        cache: ConcurrentHashMap<Any, ScopeBucket>,
        key: Any,
        lifecycle: Lifecycle,
    ): ScopeBucket {
        val mainLooper = Looper.getMainLooper()
        val isMain = Looper.myLooper() === mainLooper
        if (isMain && lifecycle.currentState == Lifecycle.State.DESTROYED) {
            return ScopeBucket()
        }
        var created = false
        val bucket = cache.computeIfAbsent(key) {
            created = true
            ScopeBucket()
        }
        if (created) {
            if (isMain) {
                registerDestroyObserverOnMain(cache, key, bucket, lifecycle)
            } else {
                val posted = Handler(mainLooper).post {
                    registerDestroyObserverOnMain(cache, key, bucket, lifecycle)
                }
                if (!posted) {
                    cache.remove(key, bucket)
                }
            }
        }
        return bucket
    }

    private fun registerDestroyObserverOnMain(
        cache: ConcurrentHashMap<Any, ScopeBucket>,
        key: Any,
        bucket: ScopeBucket,
        lifecycle: Lifecycle,
    ) {
        if (lifecycle.currentState == Lifecycle.State.DESTROYED) {
            cache.remove(key, bucket)
            return
        }
        val observer = object : LifecycleEventObserver {
            override fun onStateChanged(source: LifecycleOwner, event: Lifecycle.Event) {
                if (event == Lifecycle.Event.ON_DESTROY) {
                    cache.remove(key, bucket)
                    source.lifecycle.removeObserver(this)
                }
            }
        }
        try {
            lifecycle.addObserver(observer)
        } catch (error: Throwable) {
            cache.remove(key, bucket)
            throw error
        }
        // Close the TOCTOU window if lifecycle transitioned to DESTROYED during addObserver.
        if (lifecycle.currentState == Lifecycle.State.DESTROYED) {
            lifecycle.removeObserver(observer)
            cache.remove(key, bucket)
        }
    }

    private fun getOrCreateViewBucket(view: View): ScopeBucket {
        (view.getTag(R.id.asl_hilt_view_components) as? ScopeBucket)?.let { return it }
        return synchronized(viewTagLock) {
            (view.getTag(R.id.asl_hilt_view_components) as? ScopeBucket) ?: ScopeBucket().also {
                view.setTag(R.id.asl_hilt_view_components, it)
            }
        }
    }
}
