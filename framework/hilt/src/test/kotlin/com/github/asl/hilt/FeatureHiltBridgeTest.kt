package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewmodel.CreationExtras
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.lifecycle.RetainedLifecycle
import dagger.hilt.internal.GeneratedComponent
import dagger.hilt.internal.GeneratedComponentManager
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class FeatureHiltBridgeTest {
    private class FakeRetainedLifecycle : ActivityRetainedLifecycle {
        override fun addOnClearedListener(listener: RetainedLifecycle.OnClearedListener) = Unit

        override fun removeOnClearedListener(listener: RetainedLifecycle.OnClearedListener) = Unit
    }

    private class FakeSingletonComponent(private val app: Application) :
        GeneratedComponent,
        ApplicationContextEntryPoint {
        override fun application(): Application = app
    }

    private class FakeActivityComponent(private val lifecycle: ActivityRetainedLifecycle) :
        GeneratedComponent,
        RetainedLifecycleEntryPoint {
        override fun activityRetainedLifecycle(): ActivityRetainedLifecycle = lifecycle
    }

    private class FakeApplication :
        Application(),
        GeneratedComponentManager<Any> {
        val singletonC = FakeSingletonComponent(this)

        override fun generatedComponent(): Any = singletonC
    }

    private class FakeActivity(private val app: Application, private val activityC: Any) :
        Activity(),
        GeneratedComponentManager<Any> {
        override fun getApplication(): Application = app

        override fun generatedComponent(): Any = activityC
    }

    private class FakeService(private val app: Application) : Service() {
        override fun getApplication(): Application = app

        override fun onBind(intent: Intent?) = null
    }

    private class FakeReceiver : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) = Unit
    }

    private class SplitViewModel : ViewModel()

    private class BaseViewModel : ViewModel()

    @After
    fun tearDown() {
        FeatureHiltBridge.resetForTest()
    }

    @Test
    fun injectResolvesHostChainsForActivityServiceAndBroadcastReceiver() {
        val app = FakeApplication()
        val retainedLifecycle = FakeRetainedLifecycle()
        val activityC = FakeActivityComponent(retainedLifecycle)
        val activity = FakeActivity(app, activityC)
        val service = FakeService(app)
        val serviceC = Any()
        val receiver = FakeReceiver()

        val observed = mutableListOf<Pair<FeatureHiltContext, Any>>()
        FeatureHiltBridge.configureForTest(
            inMemoryFingerprint = { "base" },
            liveFingerprint = { "base" },
            loader = {
                listOf(
                    object : FeatureHiltContributor {
                        override fun inject(context: FeatureHiltContext, target: Any): Boolean {
                            observed += context to target
                            return true
                        }
                    },
                )
            },
        )

        FeatureHiltBridge.inject(activityC, activity)
        FeatureHiltBridge.inject(serviceC, service)
        FeatureHiltBridge.inject(app.singletonC, receiver)

        assertEquals(3, observed.size)

        val (actCtx, actTarget) = observed[0]
        assertSame(activity, actTarget)
        assertSame(app, actCtx.application)
        assertSame(app.singletonC, actCtx.baseSingletonComponent)
        assertSame(retainedLifecycle, actCtx.retainedLifecycle)
        assertSame(activityC, actCtx.baseActivityComponent)
        assertSame(activity, actCtx.activity)

        val (svcCtx, svcTarget) = observed[1]
        assertSame(service, svcTarget)
        assertSame(app, svcCtx.application)
        assertSame(app.singletonC, svcCtx.baseSingletonComponent)
        assertSame(serviceC, svcCtx.baseServiceComponent)
        assertSame(service, svcCtx.service)

        val (rcvCtx, rcvTarget) = observed[2]
        assertSame(receiver, rcvTarget)
        assertSame(app, rcvCtx.application)
        assertSame(app.singletonC, rcvCtx.baseSingletonComponent)
    }

    @Test
    fun injectRefreshesContributorsOnMissWhenSplitFingerprintChanges() {
        val app = FakeApplication()
        val receiver = FakeReceiver()
        var liveFp = "base"
        var loadCalls = 0
        var injected = false

        FeatureHiltBridge.configureForTest(
            inMemoryFingerprint = { "base" },
            liveFingerprint = { liveFp },
            loader = {
                loadCalls += 1
                if (liveFp == "base") {
                    emptyList()
                } else {
                    listOf(
                        object : FeatureHiltContributor {
                            override fun inject(context: FeatureHiltContext, target: Any): Boolean {
                                injected = (target === receiver)
                                return injected
                            }
                        },
                    )
                }
            },
        )

        try {
            FeatureHiltBridge.inject(app.singletonC, receiver)
            fail("Expected IllegalStateException when no contributor handles target")
        } catch (expected: IllegalStateException) {
            assertTrue(expected.message.orEmpty().contains(FakeReceiver::class.java.name))
        }
        assertEquals(1, loadCalls)

        liveFp = "base+splitA"
        FeatureHiltBridge.inject(app.singletonC, receiver)
        assertTrue(injected)
        assertEquals(2, loadCalls)

        // Subsequent hit reuses cached snapshot without reloading.
        FeatureHiltBridge.inject(app.singletonC, receiver)
        assertEquals(2, loadCalls)
    }

    @Test
    fun wrapViewModelFactoryDispatchesSplitViewModelAndFallsBackToBase() {
        val app = FakeApplication()
        val retainedLifecycle = FakeRetainedLifecycle()
        val activityC = FakeActivityComponent(retainedLifecycle)
        val activity = FakeActivity(app, activityC)
        val expectedSplitVm = SplitViewModel()
        val expectedBaseVm = BaseViewModel()
        var capturedContext: FeatureHiltViewModelContext? = null

        FeatureHiltBridge.configureForTest(
            inMemoryFingerprint = { "base+split" },
            liveFingerprint = { "base+split" },
            loader = {
                listOf(
                    object : FeatureHiltContributor {
                        override fun inject(context: FeatureHiltContext, target: Any): Boolean =
                            false

                        override fun createViewModel(
                            context: FeatureHiltViewModelContext,
                            modelClass: Class<out ViewModel>,
                            extras: CreationExtras,
                        ): ViewModel? {
                            capturedContext = context
                            return if (modelClass == SplitViewModel::class.java) {
                                expectedSplitVm
                            } else {
                                null
                            }
                        }
                    },
                )
            },
        )

        val baseFactory = object : ViewModelProvider.Factory {
            override fun <T : ViewModel> create(modelClass: Class<T>, extras: CreationExtras): T {
                assertEquals(BaseViewModel::class.java, modelClass)
                return requireNotNull(modelClass.cast(expectedBaseVm))
            }
        }

        val wrapped = FeatureHiltBridge.wrapViewModelFactory(baseFactory, activity, activityC)
        assertSame(expectedSplitVm, wrapped.create(SplitViewModel::class.java))
        assertSame(expectedBaseVm, wrapped.create(BaseViewModel::class.java))

        val ctx = requireNotNull(capturedContext)
        assertSame(app, ctx.application)
        assertSame(app.singletonC, ctx.baseSingletonComponent)
        assertSame(retainedLifecycle, ctx.retainedLifecycle)

        // ViewModel context must not retain a reference to the transient Activity instance.
        val providerField = FeatureHiltViewModelContext::class.java
            .getDeclaredField("baseActivityRetainedComponentProvider")
            .apply { isAccessible = true }
        val provider = providerField.get(ctx)
        assertTrue(
            provider == null || provider.javaClass.declaredFields.none { field ->
                field.isAccessible = true
                field.get(provider) === activity
            },
        )
    }
}
