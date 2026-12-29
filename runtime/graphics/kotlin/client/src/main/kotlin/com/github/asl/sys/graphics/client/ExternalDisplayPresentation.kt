package com.github.asl.sys.graphics.client

import android.app.Presentation
import android.graphics.Color
import android.graphics.PixelFormat
import android.os.Bundle
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.core.graphics.drawable.toDrawable

/**
 * Dedicated fullscreen [Presentation] hosting the single guest display [SurfaceView] on an
 * external monitor while [DisplayActivity] stays on the phone as an OLED companion surface.
 */
internal class ExternalDisplayPresentation(
    private val activity: DisplayActivity,
    display: Display,
    private var preferredDisplayModeId: Int,
    private val onSurfaceReady: (surface: Surface, width: Int, height: Int) -> Unit,
    private val onBeforeSurfaceDestroyed: () -> Unit,
    private val onDisplayLost: () -> Unit,
    private val onShowFailed: (RuntimeException) -> Unit,
) : Presentation(activity, display, android.R.style.Theme_Black_NoTitleBar_Fullscreen),
    AutoCloseable {
    private var surfaceView: SurfaceView? = null
    private var closed = false
    private var displayLostNotified = false

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
            if (closed) return
            val frame = holder.surfaceFrame
            if (frame.width() > 0 && frame.height() > 0) {
                onSurfaceReady(holder.surface, frame.width(), frame.height())
            }
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            if (closed) return
            if (width > 0 && height > 0) {
                onSurfaceReady(holder.surface, width, height)
            }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            onBeforeSurfaceDestroyed()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window?.let { w ->
            w.addFlags(
                WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON or
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                    WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL,
            )
            w.setFormat(PixelFormat.RGBA_8888)
            w.setDimAmount(0f)
            w.setBackgroundDrawable(Color.BLACK.toDrawable())
            applyPreferredDisplayMode(w, preferredDisplayModeId)
        }
        val view = SurfaceView(context).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
            holder.setFormat(PixelFormat.RGBA_8888)
            holder.addCallback(surfaceCallback)
        }
        surfaceView = view
        setContentView(view)
    }

    fun showSafely(): Boolean {
        if (closed || !display.isValid || activity.isFinishing || activity.isDestroyed) {
            return false
        }
        return try {
            show()
            true
        } catch (error: WindowManager.InvalidDisplayException) {
            Log.w(TAG, "External presentation rejected invalid display=${display.displayId}", error)
            onShowFailed(error)
            false
        } catch (error: WindowManager.BadTokenException) {
            Log.w(TAG, "External presentation rejected bad window token", error)
            onShowFailed(error)
            false
        }
    }

    fun updatePreferredDisplayMode(modeId: Int) {
        preferredDisplayModeId = modeId
        val w = window ?: return
        applyPreferredDisplayMode(w, modeId)
    }

    override fun onDisplayRemoved() {
        super.onDisplayRemoved()
        notifyDisplayLostOnce()
    }

    override fun onStop() {
        super.onStop()
        // OEM lockscreens or temporary overlays can stop the Presentation while the cable remains
        // plugged in; treat onStop as an unplug only when Android invalidates the Display itself.
        if (!closed && !display.isValid) {
            notifyDisplayLostOnce()
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        surfaceView?.holder?.removeCallback(surfaceCallback)
        surfaceView = null
        if (isShowing) {
            // Synchronous dismiss prevents Activity WindowLeaked errors during teardown/unplug.
            runCatching { dismiss() }.onFailure { error ->
                Log.w(TAG, "External presentation dismiss failed", error)
            }
        }
    }

    private fun applyPreferredDisplayMode(window: android.view.Window, modeId: Int) {
        if (modeId <= 0) return
        val attrs = window.attributes
        if (attrs.preferredDisplayModeId == modeId) return
        attrs.preferredDisplayModeId = modeId
        window.attributes = attrs
    }

    private fun notifyDisplayLostOnce() {
        if (closed || displayLostNotified) return
        displayLostNotified = true
        onDisplayLost()
    }

    private companion object {
        const val TAG = "ExternalPresentation"
    }
}
