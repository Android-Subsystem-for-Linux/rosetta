package com.github.asl.sys.graphics.client

import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.SparseArray
import android.view.InputDevice as AndroidInputDevice
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.View
import android.widget.FrameLayout
import androidx.core.graphics.Insets
import androidx.core.util.size
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.google.androidgamesdk.GameActivity
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Base [Activity][android.app.Activity] hosting `libasl.graphics.client.so`'s native input/IME
 * `ALooper` runtime and dedicated hardware display surface.
 *
 * Hides Jetpack `GameActivity`'s `mSurfaceView` and `SurfaceHolder` plumbing behind an idiomatic
 * [StateFlow] of [DisplaySurface], a synchronous pre-destroy hook for cross-process
 * `ANativeWindow` detachment, zero-JNI hover/stylus/captured-pointer forwarding, Pointer Capture
 * helpers, and 32-bit `RGBA_8888` window fidelity.
 *
 * Subclasses must declare `<meta-data android:name="android.app.lib_name"
 * android:value="asl.graphics.client" />` in their manifest entry.
 */
open class DisplayActivity : GameActivity() {
    data class DisplaySurface(val surface: Surface, val width: Int, val height: Int)

    /** Window insets that constrain the display surface, in window pixels. */
    data class WindowEdges(val cutout: Insets, val systemGestures: Insets)

    internal data class CachedMotionRange(
        val deviceId: Int,
        val axis: MotionAxis,
        val min: Float,
        val max: Float,
        val resolution: Float,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private val _displaySurface = MutableStateFlow<DisplaySurface?>(null)
    private val _windowEdges = MutableStateFlow<WindowEdges?>(null)
    private val _pointerCaptured = MutableStateFlow(false)
    private val destroyListeners = CopyOnWriteArrayList<() -> Unit>()
    private val focusListeners = CopyOnWriteArrayList<(Boolean) -> Unit>()
    private val configListeners = CopyOnWriteArrayList<() -> Unit>()
    private val pointerCaptureListeners = CopyOnWriteArrayList<(Boolean) -> Unit>()
    private val motionRangeListeners = CopyOnWriteArrayList<(CachedMotionRange) -> Unit>()
    private val cachedMotionRanges = SparseArray<List<CachedMotionRange>>()
    private var pointerCaptureTimeoutRunnable: Runnable? = null

    /** Root container whose bottom child is the native display surface. */
    val displayRoot: FrameLayout
        get() = findViewById(contentViewId)

    /** Live display surface slot, or `null` when detached/destroyed. */
    val displaySurface: StateFlow<DisplaySurface?> = _displaySurface.asStateFlow()

    /** Latest window insets relevant to the display surface, or `null` before the first dispatch. */
    val windowEdges: StateFlow<WindowEdges?> = _windowEdges.asStateFlow()

    /** Whether Android Pointer Capture is currently held by [mSurfaceView]. */
    val pointerCaptured: StateFlow<Boolean> = _pointerCaptured.asStateFlow()

    /**
     * When `true`, [mSurfaceView] is inset by the display cutout synchronously on every insets
     * dispatch so the surface lays out once at the unobstructed rectangle (no intermediate resize
     * or double guest modeset on rotation).
     */
    var avoidDisplayCutout: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            applySurfaceMargins()
        }

    /** Currently applied margins between the window and the display surface. */
    var displaySurfaceMargins: Insets = Insets.NONE
        private set

    /**
     * Toggles visibility and focusability of the underlying display surface so touch and key
     * events route to the native display engine only while a session is active. Paints the root
     * black while active so cutout margins never reveal the Activity's light theme background.
     */
    var isDisplaySurfaceActive: Boolean
        get() = mSurfaceView?.visibility == View.VISIBLE
        set(active) {
            val surface = mSurfaceView ?: return
            surface.visibility = if (active) View.VISIBLE else View.INVISIBLE
            surface.isFocusable = active
            surface.isFocusableInTouchMode = active
            if (active) {
                displayRoot.setBackgroundColor(Color.BLACK)
                surface.requestFocus()
            } else {
                releasePointerCapture()
                displayRoot.background = null
                surface.clearFocus()
            }
        }

    /**
     * Requests Android Pointer Capture on the native display surface.
     *
     * Invokes [onTimeoutFallback] if [onPointerCaptureChanged] does not confirm capture within
     * 300 ms (for example when focus is stolen or the platform declines capture).
     */
    fun requestPointerCapture(onTimeoutFallback: (() -> Unit)? = null): Boolean {
        cancelPointerCaptureTimeout()
        val surface = mSurfaceView
        if (surface == null || !isDisplaySurfaceActive || !hasWindowFocus()) {
            onTimeoutFallback?.invoke()
            return false
        }
        if (surface.hasPointerCapture()) {
            updatePointerCaptureState(true)
            return true
        }
        surface.isFocusable = true
        surface.isFocusableInTouchMode = true
        surface.requestFocus()
        surface.requestPointerCapture()
        if (onTimeoutFallback != null) {
            val timeout = Runnable {
                pointerCaptureTimeoutRunnable = null
                val captured = mSurfaceView?.hasPointerCapture() == true
                if (captured) {
                    updatePointerCaptureState(true)
                } else {
                    onTimeoutFallback.invoke()
                }
            }
            pointerCaptureTimeoutRunnable = timeout
            mainHandler.postDelayed(timeout, POINTER_CAPTURE_TIMEOUT_MS)
        }
        return true
    }

    /** Releases Android Pointer Capture from the native display surface if active. */
    fun releasePointerCapture() {
        cancelPointerCaptureTimeout()
        val surface = mSurfaceView
        if (surface != null && surface.hasPointerCapture()) {
            surface.releasePointerCapture()
        }
        if (_pointerCaptured.value) {
            updatePointerCaptureState(false)
        }
    }

    /**
     * Registers a synchronous callback invoked inside [surfaceDestroyed] before Android releases
     * the underlying `ANativeWindow`. Close the returned handle to unregister.
     */
    fun addOnBeforeSurfaceDestroyedListener(listener: () -> Unit): AutoCloseable {
        destroyListeners.add(listener)
        return AutoCloseable { destroyListeners.remove(listener) }
    }

    /**
     * Registers a callback invoked from [onWindowFocusChanged]. Close the returned handle to
     * unregister.
     */
    fun addOnWindowFocusChangedListener(listener: (Boolean) -> Unit): AutoCloseable {
        focusListeners.add(listener)
        return AutoCloseable { focusListeners.remove(listener) }
    }

    internal fun addOnConfigurationChangedListener(listener: () -> Unit): AutoCloseable {
        configListeners.add(listener)
        return AutoCloseable { configListeners.remove(listener) }
    }

    internal fun addOnPointerCaptureChangedListener(listener: (Boolean) -> Unit): AutoCloseable {
        pointerCaptureListeners.add(listener)
        return AutoCloseable { pointerCaptureListeners.remove(listener) }
    }

    internal fun addMotionRangeListener(listener: (CachedMotionRange) -> Unit): AutoCloseable {
        motionRangeListeners.add(listener)
        for (i in 0 until cachedMotionRanges.size) {
            for (range in cachedMotionRanges.valueAt(i)) {
                listener(range)
            }
        }
        return AutoCloseable { motionRangeListeners.remove(listener) }
    }

    internal fun setKeyboardCaptureEnabled(enabled: Boolean) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.BAKLAVA ||
            Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.BAKLAVA_1
        ) {
            return
        }
        val attrs = window.attributes
        if (attrs.hasKeyboardCapture() == enabled) return
        attrs.setKeyboardCaptureEnabled(enabled)
        window.attributes = attrs
    }

    internal fun setPhoneScreenBrightness(brightness: Float) {
        val attrs = window.attributes
        if (attrs.screenBrightness == brightness) return
        attrs.screenBrightness = brightness
        window.attributes = attrs
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Preserve GameActivity's built-in OnCapturedPointerListener, OnGenericMotionListener,
        // and OnTouchListener; only add hover forwarding into the same single native FIFO.
        mSurfaceView?.setOnHoverListener { _, event ->
            isDisplaySurfaceActive && processMotionEvent(event)
        }
    }

    override fun onDestroy() {
        cancelPointerCaptureTimeout()
        super.onDestroy()
    }

    override fun processMotionEvent(event: MotionEvent): Boolean {
        val deviceId = event.deviceId
        if (deviceId >= 0 && cachedMotionRanges.indexOfKey(deviceId) < 0) {
            cacheMotionRanges(deviceId, event)
        }
        return super.processMotionEvent(event)
    }

    override fun onPointerCaptureChanged(hasCapture: Boolean) {
        super.onPointerCaptureChanged(hasCapture)
        cancelPointerCaptureTimeout()
        updatePointerCaptureState(hasCapture)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) {
            cancelPointerCaptureTimeout()
            if (_pointerCaptured.value && mSurfaceView?.hasPointerCapture() != true) {
                updatePointerCaptureState(false)
            }
        }
        for (listener in focusListeners) {
            listener(hasFocus)
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        notifyConfigChanged()
    }

    override fun onMultiWindowModeChanged(isInMultiWindowMode: Boolean, newConfig: Configuration) {
        super.onMultiWindowModeChanged(isInMultiWindowMode, newConfig)
        notifyConfigChanged()
    }

    override fun onSetUpWindow() {
        // Preserve full 32-bit RGBA_8888 window fidelity instead of GameActivity's RGB_565 default.
    }

    override fun onApplyWindowInsets(v: View, insets: WindowInsetsCompat): WindowInsetsCompat {
        val result = super.onApplyWindowInsets(v, insets)
        _windowEdges.value = WindowEdges(
            cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout()),
            systemGestures = insets.getInsets(WindowInsetsCompat.Type.systemGestures()),
        )
        applySurfaceMargins()
        return result
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        super.surfaceCreated(holder)
        val frame = holder.surfaceFrame
        publishSurface(holder.surface, frame.width(), frame.height())
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        super.surfaceChanged(holder, format, width, height)
        publishSurface(holder.surface, width, height)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        for (listener in destroyListeners) {
            listener()
        }
        _displaySurface.value = null
        super.surfaceDestroyed(holder)
    }

    private fun cacheMotionRanges(deviceId: Int, event: MotionEvent) {
        val device = event.device ?: AndroidInputDevice.getDevice(deviceId)
        if (device == null) {
            cachedMotionRanges.put(deviceId, emptyList())
            return
        }
        val collected = ArrayList<CachedMotionRange>(3)
        val distRange = device.getMotionRange(MotionEvent.AXIS_DISTANCE, event.source)
            ?: device.getMotionRange(MotionEvent.AXIS_DISTANCE)
        if (distRange != null) {
            collected.add(
                CachedMotionRange(
                    deviceId = deviceId,
                    axis = MotionAxis.DISTANCE,
                    min = distRange.min,
                    max = distRange.max,
                    resolution = distRange.resolution,
                ),
            )
        }
        device.getMotionRange(MotionEvent.AXIS_X, AndroidInputDevice.SOURCE_TOUCHPAD)?.let { r ->
            collected.add(
                CachedMotionRange(
                    deviceId = deviceId,
                    axis = MotionAxis.X,
                    min = r.min,
                    max = r.max,
                    resolution = r.resolution,
                ),
            )
        }
        device.getMotionRange(MotionEvent.AXIS_Y, AndroidInputDevice.SOURCE_TOUCHPAD)?.let { r ->
            collected.add(
                CachedMotionRange(
                    deviceId = deviceId,
                    axis = MotionAxis.Y,
                    min = r.min,
                    max = r.max,
                    resolution = r.resolution,
                ),
            )
        }
        cachedMotionRanges.put(deviceId, collected)
        for (range in collected) {
            for (listener in motionRangeListeners) {
                listener(range)
            }
        }
    }

    private fun updatePointerCaptureState(captured: Boolean) {
        if (_pointerCaptured.value == captured) return
        _pointerCaptured.value = captured
        for (listener in pointerCaptureListeners) {
            listener(captured)
        }
    }

    private fun cancelPointerCaptureTimeout() {
        pointerCaptureTimeoutRunnable?.let(mainHandler::removeCallbacks)
        pointerCaptureTimeoutRunnable = null
    }

    private fun notifyConfigChanged() {
        for (listener in configListeners) {
            listener()
        }
    }

    private fun applySurfaceMargins() {
        val cutout = _windowEdges.value?.cutout
            ?: ViewCompat.getRootWindowInsets(displayRoot)
                ?.getInsets(WindowInsetsCompat.Type.displayCutout())
            ?: Insets.NONE
        val target = if (avoidDisplayCutout) cutout else Insets.NONE
        if (displaySurfaceMargins == target) return
        displaySurfaceMargins = target
        val surface = mSurfaceView ?: return
        val params = surface.layoutParams as FrameLayout.LayoutParams
        params.setMargins(target.left, target.top, target.right, target.bottom)
        surface.layoutParams = params
    }

    private fun publishSurface(surface: Surface, width: Int, height: Int) {
        if (width > 0 && height > 0) {
            _displaySurface.value = DisplaySurface(surface, width, height)
        }
    }

    private companion object {
        const val POINTER_CAPTURE_TIMEOUT_MS = 300L
    }
}
