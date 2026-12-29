package com.github.asl.sys.graphics.client

import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Orchestrates Option B single-surface external projection via [ExternalDisplayPresentation],
 * atomic Phone <-> External switching, hot preset reconfiguration via `configureDisplay`, and
 * phone OLED companion-mode guardrails.
 */
internal class ExternalProjectionController(
    private val activity: DisplayActivity,
    private val connection: DisplayConnection,
    private val monitor: ExternalDisplayMonitor,
    private val input: DisplayInputClient,
    private val onStateChanged: (isProjecting: Boolean) -> Unit,
    private val onZoomReset: () -> Unit,
    private val onSyncPhoneGeometry: () -> Unit,
    private val onReattachPhoneSurface: () -> Unit,
) : AutoCloseable {
    private val _isProjecting = MutableStateFlow(false)
    val isProjecting: StateFlow<Boolean> = _isProjecting.asStateFlow()

    var resolutionPreset: DisplayClient.ExternalResolutionPreset =
        DisplayClient.ExternalResolutionPreset.AUTO
        set(value) {
            if (field == value) return
            field = value
            reconfigureActiveDisplay()
        }

    private var presentation: ExternalDisplayPresentation? = null
    private var activeDisplayId: Int = Display.INVALID_DISPLAY
    private var activeSurfaceWidth: Int = 0
    private var activeSurfaceHeight: Int = 0
    private var started = false
    private var closed = false

    private val projectionListener = object : ExternalDisplayMonitor.ProjectionListener {
        override fun onAutoProjectRequested(display: Display) {
            startProjection(display)
        }

        override fun onExternalDisplayChanged(display: Display) {
            if (display.displayId != activeDisplayId || !_isProjecting.value) return
            reconfigureActiveDisplay()
        }

        override fun onExternalDisplayRemoved(displayId: Int) {
            if (displayId == activeDisplayId && _isProjecting.value) {
                stopProjection(reattachPhone = true)
            }
        }

        override fun onYieldedToDesktop() {
            if (_isProjecting.value) {
                stopProjection(reattachPhone = true)
            }
        }
    }

    fun start() {
        if (started || closed) return
        started = true
        monitor.setProjectionListener(projectionListener)
    }

    fun startProjection(targetDisplay: Display? = null): Boolean {
        if (closed || !started) return false
        monitor.refresh()
        val snap = monitor.state.value
        if (snap.isYieldedToDesktop) {
            Log.i(TAG, "External projection suppressed: yielded to system desktop")
            return false
        }
        val display = targetDisplay ?: monitor.currentBestDisplay() ?: return false
        if (!display.isValid) return false
        if (_isProjecting.value && activeDisplayId == display.displayId && presentation != null) {
            return true
        }
        if (_isProjecting.value) {
            stopProjection(reattachPhone = false)
        }

        val initialPlan = ExternalDisplayPolicy.resolveExternalPlanForDisplay(
            context = activity,
            display = display,
            preset = resolutionPreset,
        )
        val info = ExternalDisplayPolicy.toDisplayInfo(display)

        _isProjecting.value = true
        activeDisplayId = display.displayId
        activeSurfaceWidth = 0
        activeSurfaceHeight = 0

        // 1. Gate phone surface paths and synchronously detach previous phone surface.
        connection.surfaces.detachSurfaceBlocking()

        // 2. Engage companion-mode guardrails before showing the external presentation.
        connection.setImeOcclusion(0f)
        input.resetViewport()
        onZoomReset()
        connection.setViewport(1.0f, 0f, 0f)
        input.setExternalDisplaySize(initialPlan.kmsWidth, initialPlan.kmsHeight)
        input.setCompanionMode(true)
        onSyncPhoneGeometry()
        activity.setKeyboardCaptureEnabled(true)
        monitor.setProjectionActive(info)
        onStateChanged(true)

        // 3. Present the single external SurfaceView.
        val nextPresentation = ExternalDisplayPresentation(
            activity = activity,
            display = display,
            preferredDisplayModeId = initialPlan.preferredModeId,
            onSurfaceReady = { surface, width, height ->
                handleExternalSurfaceReady(display.displayId, surface, width, height)
            },
            onBeforeSurfaceDestroyed = {
                connection.surfaces.detachExternalSurfaceBlocking()
            },
            onDisplayLost = {
                stopProjection(reattachPhone = true)
            },
            onShowFailed = {
                stopProjection(reattachPhone = true)
            },
        )
        presentation = nextPresentation
        if (!nextPresentation.showSafely()) {
            stopProjection(reattachPhone = true)
            return false
        }
        return true
    }

    fun stopProjection(reattachPhone: Boolean = true) {
        if (!_isProjecting.value && presentation == null) {
            restoreWindowGuardrails()
            return
        }
        // Detach external surface and dismiss Presentation while _isProjecting is still true so
        // phone surface callbacks cannot race teardown before cutout margins are restored.
        connection.surfaces.detachSurfaceBlocking()
        presentation?.close()
        presentation = null
        activeDisplayId = Display.INVALID_DISPLAY
        activeSurfaceWidth = 0
        activeSurfaceHeight = 0

        restoreWindowGuardrails()
        input.setCompanionMode(false)
        input.resetViewport()
        onZoomReset()
        onSyncPhoneGeometry()
        monitor.setProjectionActive(null)
        onStateChanged(false)
        _isProjecting.value = false

        if (reattachPhone && !closed) {
            onReattachPhoneSurface()
        }
    }

    fun onActivityResume() {
        if (_isProjecting.value) {
            activity.setKeyboardCaptureEnabled(true)
        }
    }

    fun onActivityPause() {
        restoreWindowGuardrails()
    }

    override fun close() {
        if (closed) return
        closed = true
        monitor.setProjectionListener(null)
        stopProjection(reattachPhone = false)
    }

    private fun handleExternalSurfaceReady(
        displayId: Int,
        surface: Surface,
        width: Int,
        height: Int,
    ) {
        if (closed || !_isProjecting.value || displayId != activeDisplayId) return
        val liveDisplay = monitor.resolveDisplay(displayId) ?: return
        activeSurfaceWidth = width
        activeSurfaceHeight = height
        val plan = ExternalDisplayPolicy.resolveExternalPlanForDisplay(
            context = activity,
            display = liveDisplay,
            preset = resolutionPreset,
            actualSurfaceWidth = width,
            actualSurfaceHeight = height,
        )
        input.setExternalDisplaySize(plan.kmsWidth, plan.kmsHeight)
        connection.surfaces.attachExternalSurface(surface, plan)
    }

    private fun reconfigureActiveDisplay() {
        if (closed || !_isProjecting.value) return
        val liveDisplay = monitor.resolveDisplay(activeDisplayId) ?: return
        val plan = ExternalDisplayPolicy.resolveExternalPlanForDisplay(
            context = activity,
            display = liveDisplay,
            preset = resolutionPreset,
            actualSurfaceWidth = activeSurfaceWidth,
            actualSurfaceHeight = activeSurfaceHeight,
        )
        presentation?.updatePreferredDisplayMode(plan.preferredModeId)
        input.setExternalDisplaySize(plan.kmsWidth, plan.kmsHeight)
        if (activeSurfaceWidth > 0 && activeSurfaceHeight > 0) {
            connection.surfaces.configureExternalDisplay(plan)
        }
    }

    private fun restoreWindowGuardrails() {
        activity.releasePointerCapture()
        activity.setPhoneScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
        activity.setKeyboardCaptureEnabled(false)
    }

    private companion object {
        const val TAG = "ExternalProjection"
    }
}
