package com.github.asl.sys.display.client

import android.view.Surface
import android.view.SurfaceHolder
import android.view.View
import android.widget.FrameLayout
import androidx.core.graphics.Insets
import androidx.core.view.WindowInsetsCompat
import com.google.androidgamesdk.GameActivity
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Base [Activity][android.app.Activity] hosting `libasl.display.client.so`'s native input/IME
 * `ALooper` runtime and dedicated hardware display surface.
 *
 * Hides Jetpack `GameActivity`'s `mSurfaceView` and `SurfaceHolder` plumbing behind an idiomatic
 * [StateFlow] of [DisplaySurface], a synchronous pre-destroy hook for cross-process
 * `ANativeWindow` detachment, and 32-bit `RGBA_8888` window fidelity.
 *
 * Subclasses must declare `<meta-data android:name="android.app.lib_name"
 * android:value="asl.display.client" />` in their manifest entry.
 */
open class DisplayActivity : GameActivity() {
    data class DisplaySurface(val surface: Surface, val width: Int, val height: Int)

    /** Window insets that constrain the display surface, in window pixels. */
    data class WindowEdges(
        val cutout: Insets,
        val systemGestures: Insets,
        val mandatoryGestures: Insets,
    )

    private val _displaySurface = MutableStateFlow<DisplaySurface?>(null)
    private val _windowEdges = MutableStateFlow<WindowEdges?>(null)
    private val destroyListeners = CopyOnWriteArrayList<() -> Unit>()
    private val focusListeners = CopyOnWriteArrayList<(Boolean) -> Unit>()

    /** Root container whose bottom child is the native display surface. */
    val displayRoot: FrameLayout
        get() = findViewById(contentViewId)

    /** Live display surface slot, or `null` when detached/destroyed. */
    val displaySurface: StateFlow<DisplaySurface?> = _displaySurface.asStateFlow()

    /** Latest window insets relevant to the display surface, or `null` before the first dispatch. */
    val windowEdges: StateFlow<WindowEdges?> = _windowEdges.asStateFlow()

    /**
     * Margins between the window and the display surface. Touches inside the margins never reach
     * the surface, and the surface (and therefore the guest output) shrinks by the margin sizes.
     */
    var displaySurfaceMargins: Insets = Insets.NONE
        set(value) {
            if (field == value) return
            field = value
            val surface = mSurfaceView ?: return
            val params = surface.layoutParams as FrameLayout.LayoutParams
            params.setMargins(value.left, value.top, value.right, value.bottom)
            surface.layoutParams = params
        }

    /**
     * Toggles visibility and focusability of the underlying display surface so touch and key
     * events route to the native display engine only while a session is active.
     */
    var isDisplaySurfaceActive: Boolean
        get() = mSurfaceView?.visibility == View.VISIBLE
        set(active) {
            val surface = mSurfaceView ?: return
            surface.visibility = if (active) View.VISIBLE else View.INVISIBLE
            surface.isFocusable = active
            surface.isFocusableInTouchMode = active
            if (active) {
                surface.requestFocus()
            } else {
                surface.clearFocus()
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

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        for (listener in focusListeners) {
            listener(hasFocus)
        }
    }

    override fun onSetUpWindow() {
        // Preserve full 32-bit RGBA_8888 window fidelity instead of GameActivity's RGB_565 default.
    }

    override fun onApplyWindowInsets(v: View, insets: WindowInsetsCompat): WindowInsetsCompat {
        val result = super.onApplyWindowInsets(v, insets)
        _windowEdges.value = WindowEdges(
            cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout()),
            systemGestures = insets.getInsets(WindowInsetsCompat.Type.systemGestures()),
            mandatoryGestures = insets.getInsets(WindowInsetsCompat.Type.mandatorySystemGestures()),
        )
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

    private fun publishSurface(surface: Surface, width: Int, height: Int) {
        if (width > 0 && height > 0) {
            _displaySurface.value = DisplaySurface(surface, width, height)
        }
    }
}
