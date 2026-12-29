package com.github.asl.sys.graphics.client

import android.os.ParcelFileDescriptor
import android.view.HapticFeedbackConstants
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Bridges [DisplayActivity] hardware input hooks (cached `MotionRange`s, Pointer Capture,
 * configuration rotation, and [OplusPencilReceiver]) with the native UniFFI [DisplayInputClient]
 * and dispatches `ALooper` UI events into reactive flows.
 */
internal class DisplayInputBridge(
    private val activity: DisplayActivity,
    private val scope: CoroutineScope,
    val input: DisplayInputClient,
    private val onViewportChanged: (zoom: Float, panX: Float, panY: Float) -> Unit,
    private val onToggleSoftKeyboard: () -> Unit,
    private val onStateMutation: ((DisplayClient.State) -> DisplayClient.State) -> Unit,
) : AutoCloseable {
    private val _zoom = MutableStateFlow(1.0f)
    val zoom: StateFlow<Float> = _zoom.asStateFlow()

    private val _tabletActiveArea = MutableStateFlow(input.tabletActiveArea())
    val tabletActiveArea: StateFlow<TabletActiveArea> = _tabletActiveArea.asStateFlow()

    private val _stylusIndicator = MutableStateFlow(input.stylusIndicator())
    val stylusIndicator: StateFlow<StylusIndicator> = _stylusIndicator.asStateFlow()

    private val _touchVisuals = MutableSharedFlow<DisplayInputEvent.TouchVisual>(
        extraBufferCapacity = TOUCH_VISUAL_BUFFER,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val touchVisuals: SharedFlow<DisplayInputEvent.TouchVisual> = _touchVisuals.asSharedFlow()

    private val pencilReceiver = OplusPencilReceiver {
        if (!closed) {
            input.onPencilDoubleClick()
        }
    }

    private var focusHandle: AutoCloseable? = null
    private var configHandle: AutoCloseable? = null
    private var pointerCaptureHandle: AutoCloseable? = null
    private var motionRangeHandle: AutoCloseable? = null
    private var closed = false

    fun start() {
        input.setDisplayActive(true)
        input.setPointerCaptureActive(activity.pointerCaptured.value)
        focusHandle = activity.addOnWindowFocusChangedListener { hasFocus ->
            if (!hasFocus) input.releaseAll()
        }
        configHandle = activity.addOnConfigurationChangedListener {
            syncPhoneMetricsAndGeometry()
        }
        pointerCaptureHandle = activity.addOnPointerCaptureChangedListener { hasCapture ->
            onStateMutation { it.copy(pointerCaptured = hasCapture) }
            input.setPointerCaptureActive(hasCapture)
        }
        motionRangeHandle = activity.addMotionRangeListener { range ->
            input.registerMotionRange(
                deviceId = range.deviceId,
                axis = range.axis,
                min = range.min,
                max = range.max,
                resolution = range.resolution,
            )
        }
        pencilReceiver.register(activity)
        startEventLoop()
    }

    fun attachChannel(channel: ParcelFileDescriptor) {
        val fd = channel.detachFd()
        if (fd < 0) return
        try {
            input.attachInputChannelFd(fd)
        } catch (error: IllegalStateException) {
            // Native handle was already destroyed before entering Rust; close the detached fd.
            ParcelFileDescriptor.adoptFd(fd).close()
            throw error
        }
    }

    fun resetZoom() {
        input.resetViewport()
        _zoom.value = 1.0f
    }

    fun syncPhoneMetricsAndGeometry(
        surface: DisplayActivity.DisplaySurface? = activity.displaySurface.value,
    ) {
        if (closed) return
        val slot = surface ?: return
        if (slot.width <= 0 || slot.height <= 0) return
        val dm = activity.resources.displayMetrics
        val dpi = ExternalDisplayPolicy.sanitizePhoneDpi(dm.xdpi, dm.ydpi, dm.densityDpi)
        input.setViewMetrics(slot.width, slot.height, dm.density, dpi.xdpi, dpi.ydpi)
        val (physW, physH) = ExternalDisplayPolicy.sanitizePhonePhysicalSizeMm(
            widthPx = slot.width,
            heightPx = slot.height,
            rawXdpi = dm.xdpi,
            rawYdpi = dm.ydpi,
            densityDpi = dm.densityDpi,
        )
        input.sendGeometry(InputDevice.TOUCH, physW, physH)
        input.sendGeometry(InputDevice.STYLUS, physW, physH)
        val area = input.tabletActiveArea()
        _tabletActiveArea.value = area
        if (area.active && area.widthMm > 0 && area.heightMm > 0) {
            input.sendGeometry(InputDevice.GRAPHICS_TABLET, area.widthMm, area.heightMm)
        } else {
            input.sendGeometry(InputDevice.GRAPHICS_TABLET, physW, physH)
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        focusHandle?.close()
        focusHandle = null
        configHandle?.close()
        configHandle = null
        pointerCaptureHandle?.close()
        pointerCaptureHandle = null
        motionRangeHandle?.close()
        motionRangeHandle = null
        pencilReceiver.close()
        input.releaseAll()
        input.shutdown()
        input.close()
    }

    private fun startEventLoop() {
        scope.launch {
            while (isActive) {
                val next = withContext(Dispatchers.IO) {
                    try {
                        input.waitNextEvent()
                    } catch (_: IllegalStateException) {
                        null
                    }
                } ?: break
                handleInputEvent(next)
            }
        }
    }

    private fun handleInputEvent(event: DisplayInputEvent) {
        when (event) {
            is DisplayInputEvent.ViewportChanged -> {
                onViewportChanged(event.zoom, event.panX, event.panY)
                _zoom.value = event.zoom
            }

            DisplayInputEvent.ThreeFingerTap -> {
                activity.window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                onToggleSoftKeyboard()
            }

            is DisplayInputEvent.GestureFeedback -> {
                val constant = when (event.feedback) {
                    GestureFeedback.RIGHT_CLICK -> HapticFeedbackConstants.LONG_PRESS

                    GestureFeedback.DRAG_LOCK_ON,
                    GestureFeedback.DRAG_LOCK_OFF,
                    GestureFeedback.THREE_FINGER_ACTION,
                    -> HapticFeedbackConstants.VIRTUAL_KEY
                }
                activity.window.decorView.performHapticFeedback(constant)
            }

            is DisplayInputEvent.TouchVisual -> {
                _touchVisuals.tryEmit(event)
            }

            is DisplayInputEvent.DragLockChanged -> {
                onStateMutation { it.copy(dragLocked = event.locked) }
            }

            is DisplayInputEvent.StickyModifiersChanged -> {
                onStateMutation { it.copy(stickyModifiers = event.codes.toSet()) }
            }

            is DisplayInputEvent.OneShotRightClickChanged -> {
                onStateMutation { it.copy(oneShotRightClick = event.armed) }
            }

            is DisplayInputEvent.SoftKeyboardVisibilityChanged -> {
                onStateMutation { it.withImeVisibility(event.visible) }
            }

            is DisplayInputEvent.TabletActiveAreaChanged -> {
                _tabletActiveArea.value = event.area
                if (event.area.active && event.area.widthMm > 0 && event.area.heightMm > 0) {
                    input.sendGeometry(
                        InputDevice.GRAPHICS_TABLET,
                        event.area.widthMm,
                        event.area.heightMm,
                    )
                }
            }

            is DisplayInputEvent.StylusIndicatorChanged -> {
                _stylusIndicator.value = event.indicator
            }

            is DisplayInputEvent.ExpressMmbChanged -> {
                onStateMutation { it.copy(expressMmbArmed = event.armed) }
            }
        }
    }

    private companion object {
        const val TOUCH_VISUAL_BUFFER = 8
    }
}
