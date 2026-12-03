package com.github.rosetta.displaysys

import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Translates Android multitouch, touchpad gestures, hardware mouse (hover + captured relative),
 * and hardware/virtual keyboards into packed Linux `input_event` batches for `DisplayRole`.
 */
class DisplayInputBridge(private val emit: (ByteArray) -> Unit) {
    enum class TouchMode { DIRECT, TOUCHPAD }

    var touchMode: TouchMode = TouchMode.DIRECT
        set(value) {
            if (field != value) {
                cancelActiveTouches()
                resetTouchpadState()
                field = value
            }
        }

    var touchpadSensitivity: Float = 1.4f
    var viewWidth: Int = 1
    var viewHeight: Int = 1

    private val touchSlots = IntArray(LinuxInputCodec.MAX_TOUCH_SLOTS) { -1 }
    private val pressedKeys = mutableSetOf<Int>()
    private val stickyModifiers = mutableSetOf<Int>()
    private var lastMouseButtons = 0

    // Touchpad gesture tracking state.
    private var tpActive = false
    private var tpMaxPointers = 0
    private var tpDownTime = 0L
    private var tpStartX = 0f
    private var tpStartY = 0f
    private var tpLastX = 0f
    private var tpLastY = 0f
    private var tpMoved = false
    private var tpLastTapTime = 0L
    private var tpDragLocked = false
    private var tpScrollAccumX = 0f
    private var tpScrollAccumY = 0f

    fun onTouchEvent(event: MotionEvent): Boolean {
        if (isPointerSource(event)) {
            return handleMouseEvent(event, captured = false)
        }
        return when (touchMode) {
            TouchMode.DIRECT -> handleDirectTouch(event)
            TouchMode.TOUCHPAD -> handleTouchpad(event)
        }
    }

    fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (!isPointerSource(event)) return false
        return handleMouseEvent(event, captured = false)
    }

    fun onCapturedPointerEvent(event: MotionEvent): Boolean =
        handleMouseEvent(event, captured = true)

    fun onKeyEvent(event: KeyEvent): Boolean {
        val code = LinuxInputCodec.keyEventToEvdev(event)
        if (code <= 0) return false
        val action = event.action
        if (action != KeyEvent.ACTION_DOWN && action != KeyEvent.ACTION_UP) return false
        if (action == KeyEvent.ACTION_DOWN && event.repeatCount > 0) return true
        val pressed = action == KeyEvent.ACTION_DOWN
        val batch = LinuxInputCodec.Batch(4)
        val ts = event.eventTime
        if (pressed) {
            pressedKeys.add(code)
            batch.add(LinuxInputCodec.EV_KEY, code, 1, ts).syn(ts)
            if (code !in stickyModifiers && stickyModifiers.isNotEmpty()) {
                releaseStickyModifiers(batch, ts)
            }
        } else {
            pressedKeys.remove(code)
            batch.add(LinuxInputCodec.EV_KEY, code, 0, ts).syn(ts)
        }
        send(batch)
        return true
    }

    fun sendKeyTap(evdevCode: Int) {
        if (evdevCode <= 0) return
        val ts = SystemClock.uptimeMillis()
        val batch = LinuxInputCodec.Batch(8)
        batch.add(LinuxInputCodec.EV_KEY, evdevCode, 1, ts).syn(ts)
        batch.add(LinuxInputCodec.EV_KEY, evdevCode, 0, ts).syn(ts)
        if (evdevCode !in stickyModifiers && stickyModifiers.isNotEmpty()) {
            releaseStickyModifiers(batch, ts)
        }
        send(batch)
    }

    fun toggleStickyModifier(evdevCode: Int): Boolean {
        val ts = SystemClock.uptimeMillis()
        val batch = LinuxInputCodec.Batch(2)
        val active = if (stickyModifiers.remove(evdevCode)) {
            pressedKeys.remove(evdevCode)
            batch.add(LinuxInputCodec.EV_KEY, evdevCode, 0, ts).syn(ts)
            false
        } else {
            stickyModifiers.add(evdevCode)
            pressedKeys.add(evdevCode)
            batch.add(LinuxInputCodec.EV_KEY, evdevCode, 1, ts).syn(ts)
            true
        }
        send(batch)
        return active
    }

    fun isStickyModifierActive(evdevCode: Int): Boolean = evdevCode in stickyModifiers

    /** Sends an ASCII string as evdev key taps (fallback when no text-input-v3 surface is active). */
    fun sendAsciiText(text: CharSequence) {
        val ts = SystemClock.uptimeMillis()
        val batch = LinuxInputCodec.Batch(text.length * 4)
        for (ch in text) {
            val (code, shift) = LinuxInputCodec.asciiToEvdev(ch) ?: continue
            if (shift) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.KEY_LEFTSHIFT, 1, ts).syn(ts)
            }
            batch.add(LinuxInputCodec.EV_KEY, code, 1, ts).syn(ts)
            batch.add(LinuxInputCodec.EV_KEY, code, 0, ts).syn(ts)
            if (shift) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.KEY_LEFTSHIFT, 0, ts).syn(ts)
            }
        }
        send(batch)
    }

    /** Releases every held key, mouse button, and active touch slot on pause or focus loss. */
    fun releaseAll() {
        val ts = SystemClock.uptimeMillis()
        val batch = LinuxInputCodec.Batch(16)
        for (code in pressedKeys) {
            batch.add(LinuxInputCodec.EV_KEY, code, 0, ts)
        }
        pressedKeys.clear()
        stickyModifiers.clear()
        if (lastMouseButtons != 0) {
            emitButtonDelta(batch, lastMouseButtons, 0, ts)
            lastMouseButtons = 0
        }
        if (tpDragLocked) {
            batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 0, ts)
            tpDragLocked = false
        }
        appendCancelTouches(batch, ts)
        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
        resetTouchpadState()
    }

    private fun handleDirectTouch(event: MotionEvent): Boolean {
        val ts = event.eventTime
        val batch = LinuxInputCodec.Batch(event.pointerCount * 4 + 2)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val idx = event.actionIndex
                val pid = event.getPointerId(idx)
                val slot = allocateTouchSlot(pid)
                if (slot >= 0) {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, pid, ts)
                    batch.add(
                        LinuxInputCodec.EV_ABS,
                        LinuxInputCodec.ABS_MT_POSITION_X,
                        normX(event.getX(idx)),
                        ts,
                    )
                    batch.add(
                        LinuxInputCodec.EV_ABS,
                        LinuxInputCodec.ABS_MT_POSITION_Y,
                        normY(event.getY(idx)),
                        ts,
                    )
                }
            }

            MotionEvent.ACTION_MOVE -> {
                for (idx in 0 until event.pointerCount) {
                    val slot = findTouchSlot(event.getPointerId(idx))
                    if (slot >= 0) {
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                        batch.add(
                            LinuxInputCodec.EV_ABS,
                            LinuxInputCodec.ABS_MT_POSITION_X,
                            normX(event.getX(idx)),
                            ts,
                        )
                        batch.add(
                            LinuxInputCodec.EV_ABS,
                            LinuxInputCodec.ABS_MT_POSITION_Y,
                            normY(event.getY(idx)),
                            ts,
                        )
                    }
                }
            }

            MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_UP -> {
                val idx = event.actionIndex
                val slot = findTouchSlot(event.getPointerId(idx))
                if (slot >= 0) {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, -1, ts)
                    touchSlots[slot] = -1
                }
            }

            MotionEvent.ACTION_CANCEL -> appendCancelTouches(batch, ts)

            else -> return false
        }
        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
        return true
    }

    private fun handleTouchpad(event: MotionEvent): Boolean {
        val ts = event.eventTime
        val batch = LinuxInputCodec.Batch(8)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                tpActive = true
                tpMaxPointers = 1
                tpDownTime = ts
                tpStartX = event.x
                tpStartY = event.y
                tpLastX = event.x
                tpLastY = event.y
                tpMoved = false
                tpScrollAccumX = 0f
                tpScrollAccumY = 0f
                if (ts - tpLastTapTime <= DOUBLE_TAP_WINDOW_MS) {
                    tpDragLocked = true
                    batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 1, ts).syn(ts)
                }
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                tpMaxPointers = maxOf(tpMaxPointers, event.pointerCount)
                tpLastX = centroidX(event)
                tpLastY = centroidY(event)
            }

            MotionEvent.ACTION_MOVE -> {
                if (!tpActive) return true
                val cx = centroidX(event)
                val cy = centroidY(event)
                val dx = cx - tpLastX
                val dy = cy - tpLastY
                tpLastX = cx
                tpLastY = cy
                if (!tpMoved &&
                    (abs(cx - tpStartX) > TAP_SLOP_PX || abs(cy - tpStartY) > TAP_SLOP_PX)
                ) {
                    tpMoved = true
                }
                if (event.pointerCount >= 2) {
                    emitTouchpadScroll(batch, dx, dy, ts)
                } else {
                    val rx = (dx * touchpadSensitivity).roundToInt()
                    val ry = (dy * touchpadSensitivity).roundToInt()
                    if (rx != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_X, rx, ts)
                    if (ry != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_Y, ry, ts)
                    if (!batch.isEmpty) batch.syn(ts)
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                tpLastX = centroidX(event, excludeIndex = event.actionIndex)
                tpLastY = centroidY(event, excludeIndex = event.actionIndex)
            }

            MotionEvent.ACTION_UP -> {
                val quickTap = tpActive && !tpMoved && (ts - tpDownTime) <= TAP_TIMEOUT_MS
                if (tpDragLocked) {
                    batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 0, ts).syn(ts)
                    tpDragLocked = false
                } else if (quickTap) {
                    val btn = if (tpMaxPointers >=
                        2
                    ) {
                        LinuxInputCodec.BTN_RIGHT
                    } else {
                        LinuxInputCodec.BTN_LEFT
                    }
                    batch.add(LinuxInputCodec.EV_KEY, btn, 1, ts).syn(ts)
                    batch.add(LinuxInputCodec.EV_KEY, btn, 0, ts).syn(ts)
                    tpLastTapTime = if (btn == LinuxInputCodec.BTN_LEFT) ts else 0L
                }
                resetTouchpadState()
            }

            MotionEvent.ACTION_CANCEL -> {
                if (tpDragLocked) {
                    batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 0, ts).syn(ts)
                    tpDragLocked = false
                }
                resetTouchpadState()
            }

            else -> return false
        }
        send(batch)
        return true
    }

    private fun handleMouseEvent(event: MotionEvent, captured: Boolean): Boolean {
        val ts = event.eventTime
        val batch = LinuxInputCodec.Batch(8)
        val relative = captured || event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)

        when (event.actionMasked) {
            MotionEvent.ACTION_SCROLL -> {
                val v = (
                    event.getAxisValue(MotionEvent.AXIS_VSCROLL) *
                        LinuxInputCodec.WHEEL_HI_RES_STEP
                    ).roundToInt()
                val h = (
                    event.getAxisValue(MotionEvent.AXIS_HSCROLL) *
                        LinuxInputCodec.WHEEL_HI_RES_STEP
                    ).roundToInt()
                if (v !=
                    0
                ) {
                    batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_WHEEL_HI_RES, v, ts)
                }
                if (h !=
                    0
                ) {
                    batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_HWHEEL_HI_RES, h, ts)
                }
            }

            MotionEvent.ACTION_MOVE,
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_HOVER_ENTER,
            -> {
                if (relative) {
                    val rx = event.x.roundToInt()
                    val ry = event.y.roundToInt()
                    if (rx != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_X, rx, ts)
                    if (ry != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_Y, ry, ts)
                } else {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_X, normX(event.x), ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_Y, normY(event.y), ts)
                }
            }

            MotionEvent.ACTION_DOWN,
            MotionEvent.ACTION_UP,
            MotionEvent.ACTION_BUTTON_PRESS,
            MotionEvent.ACTION_BUTTON_RELEASE,
            -> {
                if (!relative) {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_X, normX(event.x), ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_Y, normY(event.y), ts)
                }
            }
        }

        val buttons = event.buttonState
        if (buttons != lastMouseButtons) {
            emitButtonDelta(batch, lastMouseButtons, buttons, ts)
            lastMouseButtons = buttons
        }

        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
        return true
    }

    private fun emitTouchpadScroll(batch: LinuxInputCodec.Batch, dx: Float, dy: Float, ts: Long) {
        tpScrollAccumX += dx
        tpScrollAccumY += dy
        val hiResPerPx = LinuxInputCodec.WHEEL_HI_RES_STEP / SCROLL_PIXELS_PER_NOTCH
        val stepV = (tpScrollAccumY * hiResPerPx).toInt()
        val stepH = (-tpScrollAccumX * hiResPerPx).toInt()
        if (stepV != 0) {
            tpScrollAccumY -= stepV / hiResPerPx
            batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_WHEEL_HI_RES, stepV, ts)
        }
        if (stepH != 0) {
            tpScrollAccumX += stepH / hiResPerPx
            batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_HWHEEL_HI_RES, stepH, ts)
        }
        if (!batch.isEmpty) batch.syn(ts)
    }

    private fun emitButtonDelta(batch: LinuxInputCodec.Batch, prev: Int, next: Int, ts: Long) {
        for ((mask, btn) in MOUSE_BUTTON_MAP) {
            val was = (prev and mask) != 0
            val now = (next and mask) != 0
            if (was != now) {
                batch.add(LinuxInputCodec.EV_KEY, btn, if (now) 1 else 0, ts)
            }
        }
    }

    private fun releaseStickyModifiers(batch: LinuxInputCodec.Batch, ts: Long) {
        for (mod in stickyModifiers) {
            pressedKeys.remove(mod)
            batch.add(LinuxInputCodec.EV_KEY, mod, 0, ts)
        }
        stickyModifiers.clear()
        batch.syn(ts)
    }

    private fun cancelActiveTouches() {
        val ts = SystemClock.uptimeMillis()
        val batch = LinuxInputCodec.Batch(16)
        appendCancelTouches(batch, ts)
        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
    }

    private fun appendCancelTouches(batch: LinuxInputCodec.Batch, ts: Long) {
        for (slot in touchSlots.indices) {
            if (touchSlots[slot] != -1) {
                batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, -2, ts)
                touchSlots[slot] = -1
            }
        }
    }

    private fun resetTouchpadState() {
        tpActive = false
        tpMaxPointers = 0
        tpMoved = false
        tpScrollAccumX = 0f
        tpScrollAccumY = 0f
    }

    private fun allocateTouchSlot(pointerId: Int): Int {
        val existing = findTouchSlot(pointerId)
        if (existing >= 0) return existing
        for (i in touchSlots.indices) {
            if (touchSlots[i] == -1) {
                touchSlots[i] = pointerId
                return i
            }
        }
        return -1
    }

    private fun findTouchSlot(pointerId: Int): Int {
        for (i in touchSlots.indices) {
            if (touchSlots[i] == pointerId) return i
        }
        return -1
    }

    private fun normX(x: Float): Int = ((x / viewWidth.coerceAtLeast(1)) * LinuxInputCodec.ABS_MAX)
        .roundToInt()
        .coerceIn(0, LinuxInputCodec.ABS_MAX)

    private fun normY(y: Float): Int = ((y / viewHeight.coerceAtLeast(1)) * LinuxInputCodec.ABS_MAX)
        .roundToInt()
        .coerceIn(0, LinuxInputCodec.ABS_MAX)

    private fun centroidX(event: MotionEvent, excludeIndex: Int = -1): Float {
        var sum = 0f
        var count = 0
        for (i in 0 until event.pointerCount) {
            if (i != excludeIndex) {
                sum += event.getX(i)
                count++
            }
        }
        return if (count > 0) sum / count else 0f
    }

    private fun centroidY(event: MotionEvent, excludeIndex: Int = -1): Float {
        var sum = 0f
        var count = 0
        for (i in 0 until event.pointerCount) {
            if (i != excludeIndex) {
                sum += event.getY(i)
                count++
            }
        }
        return if (count > 0) sum / count else 0f
    }

    private fun isPointerSource(event: MotionEvent): Boolean =
        event.isFromSource(InputDevice.SOURCE_MOUSE) ||
            event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE) ||
            event.isFromSource(InputDevice.SOURCE_TOUCHPAD) ||
            event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE

    private fun send(batch: LinuxInputCodec.Batch) {
        if (!batch.isEmpty) {
            emit(batch.toByteArray())
        }
    }

    private companion object {
        const val TAP_TIMEOUT_MS = 220L
        const val DOUBLE_TAP_WINDOW_MS = 280L
        const val TAP_SLOP_PX = 16f
        const val SCROLL_PIXELS_PER_NOTCH = 48f

        val MOUSE_BUTTON_MAP = arrayOf(
            MotionEvent.BUTTON_PRIMARY to LinuxInputCodec.BTN_LEFT,
            MotionEvent.BUTTON_SECONDARY to LinuxInputCodec.BTN_RIGHT,
            MotionEvent.BUTTON_TERTIARY to LinuxInputCodec.BTN_MIDDLE,
            MotionEvent.BUTTON_BACK to LinuxInputCodec.BTN_SIDE,
            MotionEvent.BUTTON_FORWARD to LinuxInputCodec.BTN_EXTRA,
        )
    }
}
