package com.github.asl.hilt.e2e

import android.content.Intent
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import com.github.asl.hilt.FeatureEntryPoints
import com.github.asl.hilt.e2e.base.BaseActivityBridge
import com.github.asl.hilt.e2e.base.BaseOnlyViewModel
import com.github.asl.hilt.e2e.base.BaseSingletonBridge
import com.github.asl.hilt.e2e.base.TestBaseApplication
import com.github.asl.hilt.e2e.split.SplitActivityEntryPoint
import com.github.asl.hilt.e2e.split.SplitAssistedViewModel
import com.github.asl.hilt.e2e.split.SplitBroadcastReceiver
import com.github.asl.hilt.e2e.split.SplitFragmentEntryPoint
import com.github.asl.hilt.e2e.split.SplitRetainedEntryPoint
import com.github.asl.hilt.e2e.split.SplitServiceEntryPoint
import com.github.asl.hilt.e2e.split.SplitSingletonEntryPoint
import com.github.asl.hilt.e2e.split.SplitStandardViewModel
import com.github.asl.hilt.e2e.split.SplitViewEntryPoint
import com.github.asl.hilt.e2e.split.SplitViewWithFragmentEntryPoint
import dagger.hilt.android.internal.ThreadUtil
import dagger.hilt.android.internal.managers.FragmentComponentManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test

/**
 * End-to-end verification of Split APK Hilt 2.61 injection across all 5 `@AndroidEntryPoint`
 * component types, all 7 Hilt scopes, `@SplitBridge` auto-discovery, zero-reflection retained
 * bridging, `FeatureEntryPoints`, lifecycle-bound eviction, and base/split/plain ViewModels.
 */
class SplitHiltEndToEndTest {
    @Before
    fun setUpMainThreadForJvm() {
        val field = ThreadUtil::class.java.getDeclaredField("mainThread")
        field.isAccessible = true
        field.set(null, Thread.currentThread())
    }

    @Test
    fun injectsAllFiveAndroidEntryPointTypesWithSharedScopesAndBaseBindings() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()

        val activity = TestSplitActivity(app, retainedStore).apply { performInject() }
        assertEquals("from-base-singleton", activity.baseTag)
        assertEquals(mapOf("tier" to listOf("base", "v1")), activity.baseTable)
        assertEquals("from-split-internal-module", activity.splitTag)
        assertSame(app, activity.appContext)
        assertSame(activity, activity.activityContext)
        assertSame(activity, activity.fragmentActivity)

        val fragment = TestSplitFragment(activity).apply { performInject() }
        assertSame(activity.baseRepo, fragment.baseRepo)
        assertSame(activity.baseActivityTag, fragment.baseActivityTag)
        assertSame(activity.splitSingleton, fragment.splitSingleton)
        assertSame(activity.splitRetained, fragment.splitRetained)
        assertSame(activity.splitActivity, fragment.splitActivity)
        assertSame(fragment, fragment.selfFragment)

        val activityView = TestSplitActivityView(activity)
        assertSame(activity.baseRepo, activityView.baseRepo)
        assertSame(activity.baseActivityTag, activityView.baseActivityTag)
        assertSame(activity.splitSingleton, activityView.splitSingleton)
        assertSame(activity.splitActivity, activityView.splitActivity)
        assertSame(activityView, activityView.selfView)

        val fragmentContext = FragmentComponentManager.createContextWrapper(activity, fragment)
        val fragmentView = TestSplitFragmentView(fragmentContext)
        assertSame(activity.baseRepo, fragmentView.baseRepo)
        assertSame(fragment.baseFragmentTag, fragmentView.baseFragmentTag)
        assertSame(activity.splitSingleton, fragmentView.splitSingleton)
        assertSame(activity.splitActivity, fragmentView.splitActivity)
        assertSame(fragment.splitFragment, fragmentView.splitFragment)
        assertSame(fragmentView, fragmentView.selfView)
        val secondFragmentView = TestSplitFragmentView(fragmentContext)
        assertNotSame(fragmentView.splitView, secondFragmentView.splitView)
        assertSame(fragmentView.splitFragment, secondFragmentView.splitFragment)

        val service1 = TestSplitService(app).apply { onCreate() }
        val service2 = TestSplitService(app).apply { onCreate() }
        assertSame(activity.baseRepo, service1.baseRepo)
        assertSame(activity.splitSingleton, service1.splitSingleton)
        assertSame(service1, service1.selfService)
        assertNotSame(service1.splitService, service2.splitService)
        assertNotSame(service1.baseServiceTag, service2.baseServiceTag)

        val receiver = SplitBroadcastReceiver()
        receiver.onReceive(app, Intent())
        assertEquals(1, receiver.receivedCount)
        assertSame(activity.baseRepo, receiver.baseRepo)
        assertEquals("from-base-singleton", receiver.baseTag)
        assertSame(activity.splitSingleton, receiver.splitSingleton)
        assertSame(app, receiver.appContext)
    }

    @Test
    fun resolvesSplitAndBaseEntryPointsAcrossAllSevenTiers() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()

        val splitActivity = TestSplitActivity(app, retainedStore).apply { performInject() }
        val baseActivity = TestBaseHostActivity(app, retainedStore).apply { performInject() }
        val fragment = TestSplitFragment(splitActivity).apply { performInject() }
        val activityView = TestSplitActivityView(splitActivity)
        val fragmentContext = FragmentComponentManager.createContextWrapper(splitActivity, fragment)
        val fragmentView = TestSplitFragmentView(fragmentContext)
        val service = TestSplitService(app).apply { onCreate() }

        // Split EntryPoints across all 7 component tiers reuse the exact scoped component instances.
        assertSame(
            splitActivity.splitSingleton,
            FeatureEntryPoints.fromApplication<SplitSingletonEntryPoint>(app).splitSingleton(),
        )
        assertSame(
            splitActivity.splitRetained,
            FeatureEntryPoints.fromActivity<SplitRetainedEntryPoint>(splitActivity).splitRetained(),
        )
        assertSame(
            splitActivity.splitRetained,
            FeatureEntryPoints.fromActivity<SplitRetainedEntryPoint>(baseActivity).splitRetained(),
        )
        assertSame(
            splitActivity.splitActivity,
            FeatureEntryPoints.fromActivity<SplitActivityEntryPoint>(splitActivity).splitActivity(),
        )
        assertSame(
            fragment.splitFragment,
            FeatureEntryPoints.fromFragment<SplitFragmentEntryPoint>(fragment).splitFragment(),
        )
        assertSame(
            activityView.splitView,
            FeatureEntryPoints.fromView<SplitViewEntryPoint>(activityView).splitView(),
        )
        val fragViewEp = FeatureEntryPoints.fromView<SplitViewWithFragmentEntryPoint>(fragmentView)
        assertSame(fragmentView.splitView, fragViewEp.splitView())
        assertSame(fragment.splitFragment, fragViewEp.splitFragment())
        assertNotNull(
            FeatureEntryPoints.fromService<SplitServiceEntryPoint>(service).splitService(),
        )

        // Base EntryPoints transparently fall back through FeatureEntryPoints.
        assertSame(
            splitActivity.baseRepo,
            FeatureEntryPoints.fromApplication<BaseSingletonBridge>(app).baseSingletonRepo(),
        )
        assertSame(
            splitActivity.baseActivityTag,
            FeatureEntryPoints.fromActivity<BaseActivityBridge>(splitActivity).baseActivityTag(),
        )
    }

    @Test
    fun retainsSplitActivityRetainedAcrossRecreationAndEvictsOnDestroyAndOnCleared() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()

        val activity1 = TestSplitActivity(app, retainedStore).apply { performInject() }
        val view1 = TestSplitActivityView(activity1)
        assertSame(activity1.splitActivity, view1.splitActivity)

        val fragment1 = TestSplitFragment(activity1).apply { performInject() }
        val fragmentContext = FragmentComponentManager.createContextWrapper(activity1, fragment1)
        val fragView1 = TestSplitFragmentView(fragmentContext)
        assertSame(fragment1.splitFragment, fragView1.splitFragment)

        fragment1.testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        val fragViewAfterDestroy = TestSplitFragmentView(
            FragmentComponentManager.createContextWrapper(activity1, fragment1),
        )
        assertNotSame(fragment1.splitFragment, fragViewAfterDestroy.splitFragment)

        activity1.testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        val viewAfterDestroy = TestSplitActivityView(activity1)
        assertNotSame(activity1.splitActivity, viewAfterDestroy.splitActivity)

        val activity2 = TestSplitActivity(app, retainedStore).apply { performInject() }
        assertSame(activity1.splitSingleton, activity2.splitSingleton)
        assertSame(activity1.splitRetained, activity2.splitRetained)
        assertSame(activity1.baseRetained, activity2.baseRetained)
        assertNotSame(activity1.splitActivity, activity2.splitActivity)

        retainedStore.clear()
        activity2.testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        try {
            TestSplitActivityView(activity2)
            fail(
                "Expected IllegalStateException proving RetainedC was evicted on dispatchOnCleared",
            )
        } catch (expected: java.lang.reflect.InvocationTargetException) {
            val cause = expected.targetException
            assertTrue(
                "Expected IllegalStateException from cleared RetainedLifecycleImpl, got $cause",
                cause is IllegalStateException && cause.message.orEmpty().contains("onCleared"),
            )
        }

        val freshStore = ViewModelStore()
        val activity3 = TestSplitActivity(app, freshStore).apply { performInject() }
        assertSame(activity1.splitSingleton, activity3.splitSingleton)
        assertNotSame(activity1.splitRetained, activity3.splitRetained)
    }

    @Test
    fun supportsBaseSplitAndPlainViewModelsIncludingAssistedInjectAndViewModelLifecycle() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()
        val savedStateOwner = TestSavedStateOwner(retainedStore)

        val splitActivity = TestSplitActivity(app, retainedStore).apply { performInject() }
        val baseActivity = TestBaseHostActivity(app, retainedStore).apply { performInject() }
        val splitFragment = TestSplitFragment(baseActivity).apply { performInject() }

        // 1. Base @HiltViewModel fallback works from Split Activity's wrapped factory.
        val baseVm = splitActivity.defaultViewModelProviderFactory.create(
            BaseOnlyViewModel::class.java,
            savedStateOwner.extras("base_vm"),
        )
        assertSame(splitActivity.baseRepo, baseVm.baseRepo)
        baseVm.savedStateHandle["base"] = 1
        assertEquals(1, baseVm.savedStateHandle.get<Int>("base"))

        // 2. Non-Hilt plain ViewModels pass through both 2-arg and 1-arg Factory.create().
        val plainWithExtras = baseActivity.defaultViewModelProviderFactory.create(
            PlainNoArgViewModel::class.java,
            savedStateOwner.extras("plain_vm_extras"),
        )
        val plainOneArg = baseActivity.defaultViewModelProviderFactory.create(
            PlainNoArgViewModel::class.java,
        )
        assertNotNull(plainWithExtras)
        assertNotNull(plainOneArg)

        // 3. Standard Split @HiltViewModel works from BaseHostActivity (activityViewModels).
        val stdStore = ViewModelStore()
        val stdVmFromBase = ViewModelProvider(
            stdStore,
            baseActivity.defaultViewModelProviderFactory,
            savedStateOwner.extras("split_std_vm"),
        )[SplitStandardViewModel::class.java]
        assertSame(splitActivity.baseRepo, stdVmFromBase.baseRepo)
        assertSame(splitActivity.baseRetained, stdVmFromBase.baseRetained)
        assertSame(splitActivity.splitSingleton, stdVmFromBase.splitSingleton)
        assertSame(splitActivity.splitRetained, stdVmFromBase.splitRetained)
        assertSame(stdVmFromBase.vmScoped, stdVmFromBase.vmScopedAlias)
        stdVmFromBase.savedStateHandle["counter"] = 7
        assertEquals(7, stdVmFromBase.savedStateHandle.get<Int>("counter"))
        assertEquals(0, stdVmFromBase.vmScoped.clearedCount)
        stdStore.clear()
        assertEquals(1, stdVmFromBase.vmScoped.clearedCount)

        // 4. @AssistedInject Split @HiltViewModel from SplitFragment's wrapped factory.
        val assistedStore = ViewModelStore()
        val assistedVm = ViewModelProvider(
            assistedStore,
            splitFragment.defaultViewModelProviderFactory,
            savedStateOwner.extras("split_assisted_vm") { factory ->
                (factory as SplitAssistedViewModel.Factory).create("item-42")
            },
        )[SplitAssistedViewModel::class.java]
        assertEquals("item-42", assistedVm.itemId)
        assertSame(splitActivity.baseRepo, assistedVm.baseRepo)
        assertSame(splitActivity.splitRetained, assistedVm.splitRetained)
        assistedVm.savedStateHandle["assisted"] = 2
        assertEquals(2, assistedVm.savedStateHandle.get<Int>("assisted"))
        assertEquals(0, assistedVm.vmScoped.clearedCount)
        assistedStore.clear()
        assertEquals(1, assistedVm.vmScoped.clearedCount)
    }
}
