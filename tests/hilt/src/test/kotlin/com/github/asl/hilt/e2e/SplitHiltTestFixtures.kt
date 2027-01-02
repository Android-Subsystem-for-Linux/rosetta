package com.github.asl.hilt.e2e

import android.app.Application
import android.content.Context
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
import com.github.asl.hilt.e2e.split.SplitActivity
import com.github.asl.hilt.e2e.split.SplitActivityView
import com.github.asl.hilt.e2e.split.SplitFragment
import com.github.asl.hilt.e2e.split.SplitFragmentView
import com.github.asl.hilt.e2e.split.SplitService
import dagger.hilt.android.internal.lifecycle.HiltViewModelFactory

class PlainNoArgViewModel : ViewModel()

internal class TestSavedStateOwner(private val store: ViewModelStore) :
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

internal class TestBaseHostActivity(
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

internal class StubWindow(private val ctx: Context) : Window(ctx) {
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

    override fun setContentView(view: View?, params: android.view.ViewGroup.LayoutParams?) = Unit

    override fun addContentView(view: View?, params: android.view.ViewGroup.LayoutParams?) = Unit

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

    override fun performPanelIdentifierAction(featureId: Int, id: Int, flags: Int): Boolean = false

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

    override fun superDispatchGenericMotionEvent(event: android.view.MotionEvent?): Boolean = false

    override fun peekDecorView(): View = decor

    override fun saveHierarchyState(): android.os.Bundle = android.os.Bundle()

    override fun restoreHierarchyState(savedInstanceState: android.os.Bundle?) = Unit

    override fun onActive() = Unit

    override fun setChildDrawable(featureId: Int, drawable: android.graphics.drawable.Drawable?) =
        Unit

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

    override fun setResizingCaptionDrawable(drawable: android.graphics.drawable.Drawable?) = Unit

    override fun takeSurface(callback: android.view.SurfaceHolder.Callback2?) = Unit

    override fun takeInputQueue(callback: android.view.InputQueue.Callback?) = Unit
}

internal class TestSplitActivity(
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

internal class TestSplitFragment(hostActivity: FragmentActivity) : SplitFragment() {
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

internal class TestSplitActivityView(private val hostContext: Context) :
    SplitActivityView(hostContext) {
    private val keyedTags = HashMap<Int, Any?>()
    private var ready: Boolean = false

    init {
        ready = true
        invokeProtectedInject(this)
    }

    override fun isInEditMode(): Boolean = !ready

    override fun getContext(): Context = hostContext

    override fun getTag(key: Int): Any? = keyedTags[key]

    override fun setTag(key: Int, tag: Any?) {
        keyedTags[key] = tag
    }
}

internal class TestSplitFragmentView(private val hostContext: Context) :
    SplitFragmentView(hostContext) {
    private val keyedTags = HashMap<Int, Any?>()
    private var ready: Boolean = false

    init {
        ready = true
        invokeProtectedInject(this)
    }

    override fun isInEditMode(): Boolean = !ready

    override fun getContext(): Context = hostContext

    override fun getTag(key: Int): Any? = keyedTags[key]

    override fun setTag(key: Int, tag: Any?) {
        keyedTags[key] = tag
    }
}

internal class TestSplitService(private val app: Application) : SplitService() {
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
        val field = FragmentHostCallback::class.java.getDeclaredField("activity")
        field.isAccessible = true
        field.set(this, hostActivity)
    }

    override fun onGetHost(): FragmentActivity = hostActivity
}

internal fun invokeProtectedInject(target: Any) {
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

internal fun attachFragmentHost(fragment: Fragment, hostActivity: FragmentActivity) {
    val host = TestFragmentHost(hostActivity)
    val hostField = Fragment::class.java.getDeclaredField("mHost")
    hostField.isAccessible = true
    hostField.set(fragment, host)

    val hostFmField = FragmentHostCallback::class.java.getDeclaredField("fragmentManager")
    hostFmField.isAccessible = true
    val fmField = Fragment::class.java.getDeclaredField("mFragmentManager")
    fmField.isAccessible = true
    fmField.set(fragment, hostFmField.get(host))
}

internal fun restoreActivitySavedState(activity: FragmentActivity) {
    val field = androidx.activity.ComponentActivity::class.java
        .getDeclaredField("savedStateRegistryController")
    field.isAccessible = true
    val controller = field.get(activity) as SavedStateRegistryController
    controller.performRestore(null)
}
