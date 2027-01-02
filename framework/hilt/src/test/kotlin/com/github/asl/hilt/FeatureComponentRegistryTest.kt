package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.content.Intent
import android.os.IBinder
import android.view.View
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.lifecycle.RetainedLifecycle
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * Concurrency, lifecycle-eviction, rollback, and anti-split-brain invariants for
 * [FeatureComponentRegistry].
 */
class FeatureComponentRegistryTest {
    private class FakeRetainedComponent : ActivityRetainedComponent

    private class FakeRetainedLifecycle : ActivityRetainedLifecycle {
        private val listeners = LinkedHashSet<RetainedLifecycle.OnClearedListener>()
        private var cleared = false
        val listenerRegistrations = AtomicInteger(0)

        override fun addOnClearedListener(listener: RetainedLifecycle.OnClearedListener) {
            if (cleared) {
                throw IllegalStateException("RetainedLifecycle already dispatched onCleared()")
            }
            listenerRegistrations.incrementAndGet()
            listeners.add(listener)
        }

        override fun removeOnClearedListener(listener: RetainedLifecycle.OnClearedListener) {
            if (cleared) {
                throw IllegalStateException("RetainedLifecycle already dispatched onCleared()")
            }
            listeners.remove(listener)
        }

        fun dispatchOnCleared() {
            cleared = true
            listeners.toList().forEach(RetainedLifecycle.OnClearedListener::onCleared)
        }
    }

    private class LifecycleOwnerActivity(private val customLifecycle: Lifecycle? = null) :
        Activity(),
        LifecycleOwner {
        val registry: LifecycleRegistry = LifecycleRegistry.createUnsafe(this).apply {
            handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override val lifecycle: Lifecycle
            get() = customLifecycle ?: registry
    }

    private class PlainService : Service() {
        override fun onBind(intent: Intent?): IBinder? = null
    }

    private class LifecycleOwnerService :
        Service(),
        LifecycleOwner {
        val registry: LifecycleRegistry = LifecycleRegistry.createUnsafe(this).apply {
            handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override val lifecycle: Lifecycle
            get() = registry

        override fun onBind(intent: Intent?): IBinder? = null
    }

    private class TaggedView(app: Application) : View(app) {
        private val tags = HashMap<Int, Any?>()

        override fun getTag(key: Int): Any? = tags[key]

        override fun setTag(key: Int, tag: Any?) {
            tags[key] = tag
        }
    }

    private class CountingLifecycle(private val delegate: LifecycleRegistry) : Lifecycle() {
        val addCalls = AtomicInteger(0)

        override val currentState: State
            get() = delegate.currentState

        override fun addObserver(observer: LifecycleObserver) {
            addCalls.incrementAndGet()
            delegate.addObserver(observer)
        }

        override fun removeObserver(observer: LifecycleObserver) {
            delegate.removeObserver(observer)
        }
    }

    private open class CountingContributor : FeatureHiltContributor {
        val singletonBuilds = AtomicInteger(0)
        val retainedBuilds = AtomicInteger(0)
        val activityBuilds = AtomicInteger(0)
        val viewBuilds = AtomicInteger(0)
        val serviceBuilds = AtomicInteger(0)

        override fun createSingletonComponent(
            application: Application,
            baseSingletonComponent: Any,
        ): Any = "singleton-${singletonBuilds.incrementAndGet()}-${javaClass.simpleName}"

        override fun createActivityRetainedComponent(
            singletonComponent: Any,
            context: FeatureHiltViewModelContext,
        ): Any = "retained-${retainedBuilds.incrementAndGet()}-$singletonComponent"

        override fun createActivityComponent(
            activityRetainedComponent: Any,
            context: FeatureHiltContext,
        ): Any = "activity-${activityBuilds.incrementAndGet()}-$activityRetainedComponent"

        override fun createViewComponent(
            activityComponent: Any,
            context: FeatureHiltContext,
        ): Any = "view-${viewBuilds.incrementAndGet()}-$activityComponent"

        override fun createServiceComponent(
            singletonComponent: Any,
            context: FeatureHiltContext,
        ): Any = "service-${serviceBuilds.incrementAndGet()}-$singletonComponent"
    }

    private class AlphaContributor : CountingContributor()

    private class BetaContributor : CountingContributor()

    @Test
    fun preservesAllScopedComponentsAcrossContributorReloadAndEvictsAllSplitsAtomically() {
        val registry = FeatureComponentRegistry()
        val app = Application()
        val baseSingletonC = Any()
        val retainedLifecycle = FakeRetainedLifecycle()
        val baseRetainedC = FakeRetainedComponent()
        val baseActivityC = Any()
        val activity = LifecycleOwnerActivity()
        val countingLifecycle = CountingLifecycle(activity.registry)
        val trackedActivity = LifecycleOwnerActivity(countingLifecycle)
        val context = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = baseActivityC,
            activity = trackedActivity,
        )

        val alphaBeforeReload = AlphaContributor()
        val beta = BetaContributor()
        val alphaAct1 = registry.getOrCreateActivity(alphaBeforeReload, context)
        val betaAct1 = registry.getOrCreateActivity(beta, context)
        assertNotSame(alphaAct1, betaAct1)
        // Multiple Splits sharing one host attach only one LifecycleObserver and OnClearedListener.
        assertEquals(1, countingLifecycle.addCalls.get())
        assertEquals(1, retainedLifecycle.listenerRegistrations.get())

        // Simulate SplitServiceCache reload creating a brand-new AlphaContributor instance:
        // existing SingletonC, RetainedC, and ActivityC must NOT be duplicated.
        val alphaAfterReload = AlphaContributor()
        val alphaAct2 = registry.getOrCreateActivity(alphaAfterReload, context)
        assertSame(alphaAct1, alphaAct2)
        assertEquals(0, alphaAfterReload.singletonBuilds.get())
        assertEquals(0, alphaAfterReload.retainedBuilds.get())
        assertEquals(0, alphaAfterReload.activityBuilds.get())

        // Single ON_DESTROY evicts ActivityC for BOTH Splits while keeping RetainedC alive.
        activity.registry.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        val baseActivityC2 = Any()
        val recreatedActivity = LifecycleOwnerActivity()
        val recreatedContext = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = baseActivityC2,
            activity = recreatedActivity,
        )
        val alphaActAfterRecreate = registry.getOrCreateActivity(alphaAfterReload, recreatedContext)
        assertNotSame(alphaAct1, alphaActAfterRecreate)
        // RetainedC was reused (0 new builds on alphaAfterReload) while ActivityC was rebuilt once.
        assertEquals(0, alphaAfterReload.retainedBuilds.get())
        assertEquals(1, alphaAfterReload.activityBuilds.get())
    }

    @Test
    fun rollsBackRetainedEntryWhenAddOnClearedListenerThrows() {
        val registry = FeatureComponentRegistry()
        val app = Application()
        val retainedLifecycle = FakeRetainedLifecycle()
        val vmContext = FeatureHiltViewModelContext(
            application = app,
            baseSingletonComponent = Any(),
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = FakeRetainedComponent(),
        )
        val contributor = AlphaContributor()
        val first = registry.getOrCreateRetained(contributor, vmContext)
        assertSame(first, registry.getOrCreateRetained(contributor, vmContext))

        retainedLifecycle.dispatchOnCleared()

        // First call after dispatchOnCleared() must fail fast AND must not leave a zombie entry.
        assertThrows(IllegalStateException::class.java) {
            registry.getOrCreateRetained(contributor, vmContext)
        }
        // Second call must STILL fail fast (proving rollback evicted the failed bucket).
        assertThrows(IllegalStateException::class.java) {
            registry.getOrCreateRetained(contributor, vmContext)
        }
        assertEquals(1, contributor.retainedBuilds.get())
    }

    @Test
    fun evictsWhenLifecycleTransitionsToDestroyedDuringAddObserverOrThrows() {
        val registry = FeatureComponentRegistry()
        val app = Application()
        val baseSingletonC = Any()
        val retainedLifecycle = FakeRetainedLifecycle()
        val baseRetainedC = FakeRetainedComponent()
        val contributor = AlphaContributor()

        // Case 1: Transition to DESTROYED during addObserver() without firing ON_DESTROY (TOCTOU)
        // must remove the observer and evict the bucket so the next call builds a fresh component.
        var toctouState = Lifecycle.State.CREATED
        val toctouAdds = AtomicInteger(0)
        val toctouRemoves = AtomicInteger(0)
        val toctouLifecycle = object : Lifecycle() {
            override val currentState: State
                get() = toctouState

            override fun addObserver(observer: LifecycleObserver) {
                toctouAdds.incrementAndGet()
                toctouState = State.DESTROYED
            }

            override fun removeObserver(observer: LifecycleObserver) {
                toctouRemoves.incrementAndGet()
            }
        }
        val toctouContext = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = Any(),
            activity = LifecycleOwnerActivity(toctouLifecycle),
        )
        val comp1 = registry.getOrCreateActivity(contributor, toctouContext)
        val comp2 = registry.getOrCreateActivity(contributor, toctouContext)
        assertNotSame(comp1, comp2)
        assertEquals(1, toctouAdds.get())
        assertEquals(1, toctouRemoves.get())

        // Case 2: addObserver() throwing must roll back cache entry cleanly.
        val throwingLifecycle = object : Lifecycle() {
            override val currentState: State = State.CREATED

            override fun addObserver(observer: LifecycleObserver): Unit =
                throw IllegalStateException("observer rejected")

            override fun removeObserver(observer: LifecycleObserver) = Unit
        }
        val failingContext = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = Any(),
            activity = LifecycleOwnerActivity(throwingLifecycle),
        )
        assertThrows(IllegalStateException::class.java) {
            registry.getOrCreateActivity(contributor, failingContext)
        }
        assertThrows(IllegalStateException::class.java) {
            registry.getOrCreateActivity(contributor, failingContext)
        }
    }

    @Test
    fun cachesViewInViewTagAndLifecycleServiceWithoutLeakingPlainService() {
        val registry = FeatureComponentRegistry()
        val app = Application()
        val baseSingletonC = Any()
        val retainedLifecycle = FakeRetainedLifecycle()
        val baseRetainedC = FakeRetainedComponent()
        val baseActivityC = Any()
        val activity = LifecycleOwnerActivity()
        val contributor = AlphaContributor()

        val view1 = TaggedView(app)
        val view2 = TaggedView(app)
        val viewCtx1 = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = baseActivityC,
            baseViewComponent = Any(),
            activity = activity,
            view = view1,
        )
        val viewCtx2 = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = baseRetainedC,
            baseActivityComponent = baseActivityC,
            baseViewComponent = Any(),
            activity = activity,
            view = view2,
        )
        // Same View reuses its ViewC (shared between inject and FeatureEntryPoints.fromView);
        // distinct Views get distinct ViewC instances.
        assertSame(
            registry.getOrCreateView(contributor, viewCtx1),
            registry.getOrCreateView(contributor, viewCtx1),
        )
        assertNotSame(
            registry.getOrCreateView(contributor, viewCtx1),
            registry.getOrCreateView(contributor, viewCtx2),
        )

        // LifecycleOwner Service caches and evicts on ON_DESTROY.
        val lifecycleService = LifecycleOwnerService()
        val baseLifecycleServiceC = Any()
        val lifecycleServiceCtx = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            baseServiceComponent = baseLifecycleServiceC,
            service = lifecycleService,
        )
        val sc1 = registry.getOrCreateService(contributor, lifecycleServiceCtx)
        assertSame(sc1, registry.getOrCreateService(contributor, lifecycleServiceCtx))
        lifecycleService.registry.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        assertNotSame(sc1, registry.getOrCreateService(contributor, lifecycleServiceCtx))

        // Plain non-LifecycleOwner Service remains transient (never enters a global map).
        val plainServiceCtx = FeatureHiltContext(
            application = app,
            baseSingletonComponent = baseSingletonC,
            baseServiceComponent = Any(),
            service = PlainService(),
        )
        assertNotSame(
            registry.getOrCreateService(contributor, plainServiceCtx),
            registry.getOrCreateService(contributor, plainServiceCtx),
        )
    }

    @Test
    fun deduplicatesConcurrentComponentCreationAcrossThreads() {
        val registry = FeatureComponentRegistry()
        val app = Application()
        val retainedLifecycle = FakeRetainedLifecycle()
        val threadSafeLifecycle = object : Lifecycle() {
            private val observers = mutableListOf<LifecycleEventObserver>()
            val addCount = AtomicInteger(0)

            override val currentState: State = State.CREATED

            @Synchronized
            override fun addObserver(observer: LifecycleObserver) {
                addCount.incrementAndGet()
                observers += observer as LifecycleEventObserver
            }

            @Synchronized
            override fun removeObserver(observer: LifecycleObserver) {
                observers -= observer as LifecycleEventObserver
            }
        }
        val context = FeatureHiltContext(
            application = app,
            baseSingletonComponent = Any(),
            retainedLifecycle = retainedLifecycle,
            baseActivityRetainedComponent = FakeRetainedComponent(),
            baseActivityComponent = Any(),
            activity = LifecycleOwnerActivity(threadSafeLifecycle),
        )
        val contributor = AlphaContributor()

        val pool = Executors.newFixedThreadPool(4)
        try {
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        gate.await()
                        registry.getOrCreateActivity(contributor, context)
                    },
                )
            }
            gate.countDown()
            val results = tasks.map { it.get(5, TimeUnit.SECONDS) }
            results.forEach { assertSame(results.first(), it) }
            assertEquals(1, contributor.singletonBuilds.get())
            assertEquals(1, contributor.retainedBuilds.get())
            assertEquals(1, contributor.activityBuilds.get())
            assertEquals(1, threadSafeLifecycle.addCount.get())
            assertEquals(1, retainedLifecycle.listenerRegistrations.get())
        } finally {
            pool.shutdownNow()
        }
    }
}
