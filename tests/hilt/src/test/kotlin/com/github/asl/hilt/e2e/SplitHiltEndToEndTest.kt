package com.github.asl.hilt.e2e

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewTreeObserver
import android.view.Window
import androidx.fragment.app.Fragment
import androidx.fragment.app.FragmentActivity
import androidx.fragment.app.FragmentHostCallback
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.SAVED_STATE_REGISTRY_OWNER_KEY
import androidx.lifecycle.VIEW_MODEL_STORE_OWNER_KEY
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.enableSavedStateHandles
import androidx.lifecycle.viewmodel.CreationExtras
import androidx.lifecycle.viewmodel.MutableCreationExtras
import androidx.savedstate.SavedStateRegistry
import androidx.savedstate.SavedStateRegistryController
import androidx.savedstate.SavedStateRegistryOwner
import com.github.asl.hilt.e2e.base.BaseHostActivity
import com.github.asl.hilt.e2e.base.BaseOnlyViewModel
import com.github.asl.hilt.e2e.base.TestBaseApplication
import com.github.asl.hilt.e2e.split.SplitActivity
import com.github.asl.hilt.e2e.split.SplitActivityView
import com.github.asl.hilt.e2e.split.SplitAssistedViewModel
import com.github.asl.hilt.e2e.split.SplitBroadcastReceiver
import com.github.asl.hilt.e2e.split.SplitFragment
import com.github.asl.hilt.e2e.split.SplitFragmentView
import com.github.asl.hilt.e2e.split.SplitService
import com.github.asl.hilt.e2e.split.SplitStandardViewModel
import dagger.hilt.android.internal.ThreadUtil
import dagger.hilt.android.internal.lifecycle.HiltViewModelFactory
import dagger.hilt.android.internal.managers.FragmentComponentManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test

/**
 * End-to-end verification of Split APK Hilt 2.61 injection across all 5 `@AndroidEntryPoint`
 * component types, all 7 Hilt scopes, lifecycle-bound eviction, and base/split `@HiltViewModel`
 * creation (including `SavedStateHandle`, `@ViewModelScoped`, `@AssistedInject`, and
 * `ViewModelLifecycle.onCleared`).
 */
class SplitHiltEndToEndTest {
    private class TestSavedStateOwner(private val store: ViewModelStore) :
        SavedStateRegistryOwner,
        ViewModelStoreOwner {
        private val registry = LifecycleRegistry.createUnsafe(this)
        private val controller = SavedStateRegistryController.create(this)

        init {
            controller.performAttach()
            controller.performRestore(null)
            enableSavedStateHandles()
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override val lifecycle: Lifecycle get() = registry

        override val savedStateRegistry: SavedStateRegistry get() = controller.savedStateRegistry

        override val viewModelStore: ViewModelStore get() = store

        fun extras(key: String, callback: ((Any) -> ViewModel)? = null): CreationExtras =
            MutableCreationExtras().apply {
                set(SAVED_STATE_REGISTRY_OWNER_KEY, this@TestSavedStateOwner)
                set(VIEW_MODEL_STORE_OWNER_KEY, this@TestSavedStateOwner)
                set(ViewModelProvider.VIEW_MODEL_KEY, key)
                if (callback != null) {
                    set(HiltViewModelFactory.CREATION_CALLBACK_KEY, callback)
                }
            }
    }

    private class TestBaseHostActivity(
        private val app: Application,
        private val store: ViewModelStore,
    ) : BaseHostActivity() {
        private var registry: LifecycleRegistry? = null

        val testLifecycle: LifecycleRegistry
            get() = registry ?: LifecycleRegistry.createUnsafe(this).also { registry = it }

        init {
            restoreActivitySavedState(this)
            testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override fun getApplication(): Application = app

        override fun getApplicationContext(): Context = app

        override val lifecycle: Lifecycle get() = testLifecycle

        override val viewModelStore: ViewModelStore get() = store

        fun performInject() {
            invokeProtectedInject(this)
        }
    }

    private class StubWindow(private val ctx: Context) : Window(ctx) {
        private val observer: ViewTreeObserver = ViewTreeObserver::class.java
            .getDeclaredConstructor()
            .apply { isAccessible = true }
            .newInstance()
        private val decor = object : View(ctx) {
            override fun getViewTreeObserver(): ViewTreeObserver = observer
        }

        override fun getDecorView(): View = decor

        override fun isFloating(): Boolean = false

        override fun setContentView(layoutResID: Int) = Unit

        override fun setContentView(view: View?) = Unit

        override fun setContentView(view: View?, params: android.view.ViewGroup.LayoutParams?) =
            Unit

        override fun addContentView(view: View?, params: android.view.ViewGroup.LayoutParams?) =
            Unit

        override fun getCurrentFocus(): View? = null

        override fun getLayoutInflater(): android.view.LayoutInflater = error("unused in JVM test")

        override fun setTitle(title: CharSequence?) = Unit

        @Deprecated("Overrides deprecated android.view.Window member for JVM test stub")
        override fun setTitleColor(textColor: Int) = Unit

        override fun openPanel(featureId: Int, event: android.view.KeyEvent?) = Unit

        override fun closePanel(featureId: Int) = Unit

        override fun togglePanel(featureId: Int, event: android.view.KeyEvent?) = Unit

        override fun invalidatePanelMenu(featureId: Int) = Unit

        override fun performPanelShortcut(
            featureId: Int,
            keyCode: Int,
            event: android.view.KeyEvent?,
            flags: Int,
        ): Boolean = false

        override fun performPanelIdentifierAction(featureId: Int, id: Int, flags: Int): Boolean =
            false

        override fun closeAllPanels() = Unit

        override fun performContextMenuIdentifierAction(id: Int, flags: Int): Boolean = false

        override fun onConfigurationChanged(newConfig: android.content.res.Configuration?) = Unit

        override fun setBackgroundDrawable(drawable: android.graphics.drawable.Drawable?) = Unit

        override fun setFeatureDrawableResource(featureId: Int, resId: Int) = Unit

        override fun setFeatureDrawableUri(featureId: Int, uri: android.net.Uri?) = Unit

        override fun setFeatureDrawable(
            featureId: Int,
            drawable: android.graphics.drawable.Drawable?,
        ) = Unit

        override fun setFeatureDrawableAlpha(featureId: Int, alpha: Int) = Unit

        override fun setFeatureInt(featureId: Int, value: Int) = Unit

        override fun takeKeyEvents(get: Boolean) = Unit

        override fun superDispatchKeyEvent(event: android.view.KeyEvent?): Boolean = false

        override fun superDispatchKeyShortcutEvent(event: android.view.KeyEvent?): Boolean = false

        override fun superDispatchTouchEvent(event: android.view.MotionEvent?): Boolean = false

        override fun superDispatchTrackballEvent(event: android.view.MotionEvent?): Boolean = false

        override fun superDispatchGenericMotionEvent(event: android.view.MotionEvent?): Boolean =
            false

        override fun peekDecorView(): View = decor

        override fun saveHierarchyState(): android.os.Bundle = android.os.Bundle()

        override fun restoreHierarchyState(savedInstanceState: android.os.Bundle?) = Unit

        override fun onActive() = Unit

        override fun setChildDrawable(
            featureId: Int,
            drawable: android.graphics.drawable.Drawable?,
        ) = Unit

        override fun setChildInt(featureId: Int, value: Int) = Unit

        override fun isShortcutKey(keyCode: Int, event: android.view.KeyEvent?): Boolean = false

        override fun setVolumeControlStream(streamType: Int) = Unit

        override fun getVolumeControlStream(): Int = 0

        @Deprecated("Overrides deprecated android.view.Window member for JVM test stub")
        override fun getStatusBarColor(): Int = 0

        @Deprecated("Overrides deprecated android.view.Window member for JVM test stub")
        override fun setStatusBarColor(color: Int) = Unit

        @Deprecated("Overrides deprecated android.view.Window member for JVM test stub")
        override fun getNavigationBarColor(): Int = 0

        @Deprecated("Overrides deprecated android.view.Window member for JVM test stub")
        override fun setNavigationBarColor(color: Int) = Unit

        override fun setDecorCaptionShade(decorCaptionShade: Int) = Unit

        override fun setResizingCaptionDrawable(drawable: android.graphics.drawable.Drawable?) =
            Unit

        override fun takeSurface(callback: android.view.SurfaceHolder.Callback2?) = Unit

        override fun takeInputQueue(callback: android.view.InputQueue.Callback?) = Unit
    }

    private class TestSplitActivity(
        private val app: Application,
        private val store: ViewModelStore,
        private val changingConfigurations: Boolean = true,
    ) : SplitActivity() {
        private var registry: LifecycleRegistry? = null
        private val stubWindow: Window = StubWindow(app)

        val testLifecycle: LifecycleRegistry
            get() = registry ?: LifecycleRegistry.createUnsafe(this).also { registry = it }

        init {
            restoreActivitySavedState(this)
            testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override fun getApplication(): Application = app

        override fun getApplicationContext(): Context = app

        override fun getWindow(): Window = stubWindow

        override fun isChangingConfigurations(): Boolean = changingConfigurations

        override val lifecycle: Lifecycle get() = testLifecycle

        override val viewModelStore: ViewModelStore get() = store

        fun performInject() {
            invokeProtectedInject(this)
        }
    }

    private class TestSplitFragment(hostActivity: FragmentActivity) : SplitFragment() {
        private var registry: LifecycleRegistry? = null

        val testLifecycle: LifecycleRegistry
            get() = registry ?: LifecycleRegistry.createUnsafe(this).also { registry = it }

        init {
            attachFragmentHost(this, hostActivity)
            testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        }

        override val lifecycle: Lifecycle get() = testLifecycle

        fun performInject() {
            invokeProtectedInject(this)
        }
    }

    private class TestSplitActivityView(private val hostContext: Context) :
        SplitActivityView(hostContext) {
        private var ready: Boolean = false

        init {
            ready = true
            invokeProtectedInject(this)
        }

        override fun isInEditMode(): Boolean = !ready

        override fun getContext(): Context = hostContext
    }

    private class TestSplitFragmentView(private val hostContext: Context) :
        SplitFragmentView(hostContext) {
        private var ready: Boolean = false

        init {
            ready = true
            invokeProtectedInject(this)
        }

        override fun isInEditMode(): Boolean = !ready

        override fun getContext(): Context = hostContext
    }

    private class TestSplitService(private val app: Application) : SplitService() {
        override fun getApplication(): Application = app

        override fun getApplicationContext(): Context = app
    }

    private class TestFragmentHost(private val hostActivity: FragmentActivity) :
        FragmentHostCallback<FragmentActivity>(
            hostActivity,
            Handler(Looper.getMainLooper()),
            0,
        ) {
        init {
            val field = FragmentHostCallback::class.java.getDeclaredField("mActivity")
            field.isAccessible = true
            field.set(this, hostActivity)
        }

        override fun onGetHost(): FragmentActivity = hostActivity
    }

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

        // 1. Activity
        val activity = TestSplitActivity(app, retainedStore)
        activity.performInject()
        assertEquals("from-base-singleton", activity.baseTag)
        assertEquals(mapOf("tier" to listOf("base", "v1")), activity.baseTable)
        assertEquals("from-split-internal-module", activity.splitTag)
        assertSame(app, activity.appContext)
        assertSame(activity, activity.activityContext)
        assertSame(activity, activity.fragmentActivity)

        // 2. Fragment (hosted in SplitActivity)
        val fragment = TestSplitFragment(activity)
        fragment.performInject()
        assertSame(activity.baseRepo, fragment.baseRepo)
        assertSame(activity.baseActivityTag, fragment.baseActivityTag)
        assertSame(activity.splitSingleton, fragment.splitSingleton)
        assertSame(activity.splitRetained, fragment.splitRetained)
        assertSame(activity.splitActivity, fragment.splitActivity)
        assertSame(fragment, fragment.selfFragment)

        // 3a. Activity-hosted View
        val activityView = TestSplitActivityView(activity)
        assertSame(activity.baseRepo, activityView.baseRepo)
        assertSame(activity.baseActivityTag, activityView.baseActivityTag)
        assertSame(activity.splitSingleton, activityView.splitSingleton)
        assertSame(activity.splitActivity, activityView.splitActivity)
        assertSame(activityView, activityView.selfView)

        // 3b. Fragment-hosted @WithFragmentBindings View
        val fragmentContext = FragmentComponentManager.createContextWrapper(activity, fragment)
        val fragmentView = TestSplitFragmentView(fragmentContext)
        assertSame(activity.baseRepo, fragmentView.baseRepo)
        assertSame(fragment.baseFragmentTag, fragmentView.baseFragmentTag)
        assertSame(activity.splitSingleton, fragmentView.splitSingleton)
        assertSame(activity.splitActivity, fragmentView.splitActivity)
        assertSame(fragment.splitFragment, fragmentView.splitFragment)
        assertSame(fragmentView, fragmentView.selfView)
        // ViewScoped is not cached across distinct View instances.
        val secondFragmentView = TestSplitFragmentView(fragmentContext)
        assertNotSame(fragmentView.splitView, secondFragmentView.splitView)
        assertSame(fragmentView.splitFragment, secondFragmentView.splitFragment)

        // 4. Service
        val service1 = TestSplitService(app).apply { onCreate() }
        val service2 = TestSplitService(app).apply { onCreate() }
        assertSame(activity.baseRepo, service1.baseRepo)
        assertSame(activity.splitSingleton, service1.splitSingleton)
        assertSame(service1, service1.selfService)
        assertNotSame(service1.splitService, service2.splitService)
        assertNotSame(service1.baseServiceTag, service2.baseServiceTag)

        // 5. BroadcastReceiver
        val receiver = SplitBroadcastReceiver()
        receiver.onReceive(app, Intent())
        assertEquals(1, receiver.receivedCount)
        assertSame(activity.baseRepo, receiver.baseRepo)
        assertEquals("from-base-singleton", receiver.baseTag)
        assertSame(activity.splitSingleton, receiver.splitSingleton)
        assertSame(app, receiver.appContext)
    }

    @Test
    fun retainsSplitActivityRetainedAcrossRecreationAndEvictsOnDestroyAndOnCleared() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()

        val activity1 = TestSplitActivity(app, retainedStore)
        activity1.performInject()
        val view1 = TestSplitActivityView(activity1)
        assertSame(activity1.splitActivity, view1.splitActivity)

        val fragment1 = TestSplitFragment(activity1)
        fragment1.performInject()
        val fragmentContext = FragmentComponentManager.createContextWrapper(activity1, fragment1)
        val fragView1 = TestSplitFragmentView(fragmentContext)
        assertSame(fragment1.splitFragment, fragView1.splitFragment)

        // Evict FragmentC on Fragment ON_DESTROY: subsequent view injection sees a fresh
        // SplitFragmentState if the same baseFragmentC key is ever queried again.
        fragment1.testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        val fragViewAfterDestroy = TestSplitFragmentView(
            FragmentComponentManager.createContextWrapper(activity1, fragment1),
        )
        assertNotSame(fragment1.splitFragment, fragViewAfterDestroy.splitFragment)

        // Evict ActivityC on Activity ON_DESTROY: subsequent injection using the same
        // baseActivityC key creates a fresh SplitActivityState rather than leaking the old one.
        activity1.testLifecycle.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        val viewAfterDestroy = TestSplitActivityView(activity1)
        assertNotSame(activity1.splitActivity, viewAfterDestroy.splitActivity)

        // Recreate Activity with the SAME ViewModelStore (simulating configuration change):
        // SplitRetainedState and BaseRetainedRepo MUST survive, while SplitActivityState is fresh!
        val activity2 = TestSplitActivity(app, retainedStore)
        activity2.performInject()
        assertSame(activity1.splitSingleton, activity2.splitSingleton)
        assertSame(activity1.splitRetained, activity2.splitRetained)
        assertSame(activity1.baseRetained, activity2.baseRetained)
        assertNotSame(activity1.splitActivity, activity2.splitActivity)

        // Clear the retained ViewModelStore -> fires ActivityRetainedComponentViewModel.onCleared()
        // -> RetainedLifecycleImpl.dispatchOnCleared() -> evicts Split's ActivityRetainedC!
        retainedStore.clear()

        // Proves deterministic eviction from retainedComponents: re-injecting a view bound to
        // activity2 (after ON_DESTROY clears its ActivityC) must rebuild RetainedC and attempt to
        // register a new OnClearedListener on the already-dispatched RetainedLifecycleImpl, which
        // throws IllegalStateException (would silently return a leaked RetainedC if not evicted!).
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

        // A new ViewModelStore (new Activity session) gets a fresh SplitRetainedState while
        // still sharing SplitSingletonState.
        val freshStore = ViewModelStore()
        val activity3 = TestSplitActivity(app, freshStore)
        activity3.performInject()
        assertSame(activity1.splitSingleton, activity3.splitSingleton)
        assertNotSame(activity1.splitRetained, activity3.splitRetained)
    }

    @Test
    fun supportsBaseAndSplitHiltViewModelsIncludingAssistedInjectAndViewModelLifecycle() {
        val app = TestBaseApplication().apply { onCreate() }
        val retainedStore = ViewModelStore()
        val savedStateOwner = TestSavedStateOwner(retainedStore)

        // Test BOTH a Split Activity AND a Base Host Activity (for Split Fragments calling
        // activityViewModels<SplitVM>() on base's Activity!).
        val splitActivity = TestSplitActivity(app, retainedStore).apply { performInject() }
        val baseActivity = TestBaseHostActivity(app, retainedStore).apply { performInject() }
        val splitFragment = TestSplitFragment(baseActivity).apply { performInject() }

        // 1. Base @HiltViewModel fallback works from Split Activity's wrapped factory.
        val splitFactory = splitActivity.defaultViewModelProviderFactory
        val baseVm = splitFactory.create(
            BaseOnlyViewModel::class.java,
            savedStateOwner.extras("base_vm"),
        )
        assertSame(splitActivity.baseRepo, baseVm.baseRepo)
        baseVm.savedStateHandle["base"] = 1
        assertEquals(1, baseVm.savedStateHandle.get<Int>("base"))

        // 2. Standard Split @HiltViewModel with SavedStateHandle + @ViewModelScoped +
        // @ActivityRetainedScoped (both base & split) works from BOTH SplitActivity AND
        // BaseHostActivity AND SplitFragment!
        val stdVmFromBase = baseActivity.defaultViewModelProviderFactory.create(
            SplitStandardViewModel::class.java,
            savedStateOwner.extras("split_std_vm"),
        )
        assertSame(splitActivity.baseRepo, stdVmFromBase.baseRepo)
        assertSame(splitActivity.baseRetained, stdVmFromBase.baseRetained)
        assertSame(splitActivity.splitSingleton, stdVmFromBase.splitSingleton)
        assertSame(splitActivity.splitRetained, stdVmFromBase.splitRetained)
        assertSame(stdVmFromBase.vmScoped, stdVmFromBase.vmScopedAlias)
        stdVmFromBase.savedStateHandle["counter"] = 7
        assertEquals(7, stdVmFromBase.savedStateHandle.get<Int>("counter"))

        // 3. ViewModelLifecycle.OnClearedListener fires when ViewModel is cleared!
        assertEquals(0, stdVmFromBase.vmScoped.clearedCount)
        clearViewModel(stdVmFromBase)
        assertEquals(1, stdVmFromBase.vmScoped.clearedCount)

        // 4. @AssistedInject Split @HiltViewModel from SplitFragment's wrapped factory.
        val assistedVm = splitFragment.defaultViewModelProviderFactory.create(
            SplitAssistedViewModel::class.java,
            savedStateOwner.extras("split_assisted_vm") { factory ->
                (factory as SplitAssistedViewModel.Factory).create("item-42")
            },
        )
        assertEquals("item-42", assistedVm.itemId)
        assertSame(splitActivity.baseRepo, assistedVm.baseRepo)
        assertSame(splitActivity.splitRetained, assistedVm.splitRetained)
        assistedVm.savedStateHandle["assisted"] = 2
        assertEquals(2, assistedVm.savedStateHandle.get<Int>("assisted"))
        assertEquals(0, assistedVm.vmScoped.clearedCount)
        clearViewModel(assistedVm)
        assertEquals(1, assistedVm.vmScoped.clearedCount)
    }

    private companion object {
        fun invokeProtectedInject(target: Any) {
            var cls: Class<*>? = target.javaClass
            while (cls != null) {
                try {
                    val method = cls.getDeclaredMethod("inject")
                    method.isAccessible = true
                    method.invoke(target)
                    return
                } catch (_: NoSuchMethodException) {
                    cls = cls.superclass
                }
            }
            error("No protected inject() method found on ${target.javaClass.name}")
        }

        fun attachFragmentHost(fragment: Fragment, hostActivity: FragmentActivity) {
            val host = TestFragmentHost(hostActivity)
            val hostField = Fragment::class.java.getDeclaredField("mHost")
            hostField.isAccessible = true
            hostField.set(fragment, host)

            val hostFmField = FragmentHostCallback::class.java.getDeclaredField("mFragmentManager")
            hostFmField.isAccessible = true
            val fmField = Fragment::class.java.getDeclaredField("mFragmentManager")
            fmField.isAccessible = true
            fmField.set(fragment, hostFmField.get(host))
        }

        fun clearViewModel(viewModel: ViewModel) {
            val clearMethod = ViewModel::class.java.getDeclaredMethod("clear\$lifecycle_viewmodel")
            clearMethod.isAccessible = true
            clearMethod.invoke(viewModel)
        }

        fun restoreActivitySavedState(activity: FragmentActivity) {
            val field = androidx.activity.ComponentActivity::class.java
                .getDeclaredField("savedStateRegistryController")
            field.isAccessible = true
            val controller = field.get(activity) as SavedStateRegistryController
            controller.performRestore(null)
        }
    }
}
