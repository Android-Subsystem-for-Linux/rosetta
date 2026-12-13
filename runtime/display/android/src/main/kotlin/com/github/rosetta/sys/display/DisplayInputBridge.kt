package com.github.rosetta.sys.display

import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.roundToInt

/**
 * Translates Android touch gestures (native 10-point multitouch, trackpad, touch-pointer),
 * hardware mouse (absolute hover + captured relative), and keyboards into per-device Linux
 * `input_event` SEQPACKET packets targeting `/dev/input/event0..3`.
 */
class DisplayInputBridge(
    private val emit: (ByteArray) -> Unit,
    private val callbacks: Callbacks = NoOpCallbacks,
    private val clockMs: () -> Long = SystemClock::uptimeMillis,
) {
    enum class TouchMode { TOUCHPAD, TOUCH_POINTER, MULTITOUCH }

    enum class GestureFeedback { RIGHT_CLICK, DRAG_LOCK_ON, DRAG_LOCK_OFF }

    enum class TouchVisual { TAP, RIGHT_CLICK, LONG_PRESS_START, LONG_PRESS_CANCEL }

    interface Callbacks {
        fun onViewportChanged(zoom: Float, panX: Float, panY: Float) {}

        fun onThreeFingerTap() {}

        fun onGestureFeedback(feedback: GestureFeedback) {}

        fun onTouchVisual(kind: TouchVisual, x: Float, y: Float) {}

        fun onDragLockChanged(locked: Boolean) {}

        fun onStickyModifiersChanged(active: Set<Int>) {}

        fun onScheduleLongPress(delayMs: Long, action: () -> Unit) {}

        fun onCancelLongPress() {}
    }

    private val pointerGestures =
        DisplayPointerGestureRecognizer(::send, ::emitWheelEvents, callbacks, clockMs)
    private val touchSlots = IntArray(LinuxInputCodec.MAX_TOUCH_SLOTS) { -1 }
    private val pressedKeys = mutableSetOf<Int>()
    private val stickyModifiers = mutableSetOf<Int>()
    private val virtualButtons = mutableSetOf<Int>()
    private var lastRelMouseButtons = 0
    private var lastAbsMouseButtons = 0
    private var wheelRemV = 0
    private var wheelRemH = 0
    private var nextTrackingId = 1
    private var primaryTouchSlot = -1

    var touchMode: TouchMode = TouchMode.MULTITOUCH
        set(value) {
            if (field != value) {
                cancelActiveGestures(clockMs())
                field = value
            }
        }

    var touchpadSensitivity: Float
        get() = pointerGestures.sensitivity
        set(value) {
            pointerGestures.sensitivity = value
        }

    var naturalScroll: Boolean
        get() = pointerGestures.naturalScroll
        set(value) {
            pointerGestures.naturalScroll = value
        }

    var density: Float
        get() = pointerGestures.density
        set(value) {
            pointerGestures.density = value
        }

    var viewWidth: Int
        get() = pointerGestures.viewWidth
        set(value) {
            pointerGestures.viewWidth = value
        }

    var viewHeight: Int
        get() = pointerGestures.viewHeight
        set(value) {
            pointerGestures.viewHeight = value
        }

    val viewportZoom: Float get() = pointerGestures.viewportZoom
    val viewportPanX: Float get() = pointerGestures.viewportPanX
    val viewportPanY: Float get() = pointerGestures.viewportPanY
    val isDragLocked: Boolean get() = pointerGestures.virtualDragLocked
    val hasStickyModifiers: Boolean get() = stickyModifiers.isNotEmpty()

    fun activeStickyModifiers(): Set<Int> = stickyModifiers.toSet()

    fun onTouchEvent(event: MotionEvent): Boolean {
        if (isPointerSource(event)) {
            return handleMouseEvent(event, captured = false)
        }
        val points = Array(event.pointerCount) { i ->
            DisplayPointerGestureRecognizer.TouchPoint(
                event.getPointerId(i),
                event.getX(i),
                event.getY(i),
            )
        }
        return processTouchFrame(event.actionMasked, event.actionIndex, event.eventTime, points)
    }

    internal fun processTouchFrame(
        action: Int,
        actionIndex: Int,
        timeMs: Long,
        points: Array<DisplayPointerGestureRecognizer.TouchPoint>,
    ): Boolean = when (touchMode) {
        TouchMode.MULTITOUCH -> handleMultitouch(action, actionIndex, timeMs, points)

        TouchMode.TOUCHPAD, TouchMode.TOUCH_POINTER ->
            pointerGestures.process(touchMode, action, actionIndex, timeMs, points)
    }

    fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (!isPointerSource(event)) return false
        return handleMouseEvent(event, captured = false)
    }

    fun onCapturedPointerEvent(event: MotionEvent): Boolean =
        handleMouseEvent(event, captured = true)

    fun resetViewport() = pointerGestures.resetViewport()

    fun setViewportZoom(zoom: Float) = pointerGestures.setViewportZoom(zoom)

    fun sendScroll(deltaVHiRes: Int, deltaHHiRes: Int = 0) {
        if (deltaVHiRes == 0 && deltaHHiRes == 0) return
        emitWheelEvents(deltaVHiRes, deltaHHiRes, clockMs())
    }

    fun setVirtualMouseButton(evdevButton: Int, pressed: Boolean) {
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_REL_MOUSE, 4)
        if (pressed) {
            if (evdevButton == LinuxInputCodec.BTN_LEFT && pointerGestures.virtualDragLocked) {
                pointerGestures.virtualDragLocked = false
                callbacks.onDragLockChanged(false)
            }
            if (virtualButtons.add(evdevButton)) {
                batch.add(LinuxInputCodec.EV_KEY, evdevButton, 1, ts).syn(ts)
            }
        } else if (virtualButtons.remove(evdevButton)) {
            batch.add(LinuxInputCodec.EV_KEY, evdevButton, 0, ts).syn(ts)
        }
        send(batch)
    }

    fun setDragLock(locked: Boolean) {
        if (pointerGestures.virtualDragLocked == locked) return
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_REL_MOUSE, 4)
        pointerGestures.virtualDragLocked = locked
        if (locked) {
            if (virtualButtons.add(LinuxInputCodec.BTN_LEFT)) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 1, ts).syn(ts)
            }
            callbacks.onGestureFeedback(GestureFeedback.DRAG_LOCK_ON)
        } else {
            if (virtualButtons.remove(LinuxInputCodec.BTN_LEFT)) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 0, ts).syn(ts)
            }
            callbacks.onGestureFeedback(GestureFeedback.DRAG_LOCK_OFF)
        }
        callbacks.onDragLockChanged(locked)
        send(batch)
    }

    fun toggleDragLock(): Boolean {
        setDragLock(!pointerGestures.virtualDragLocked)
        return pointerGestures.virtualDragLocked
    }

    fun onKeyEvent(event: KeyEvent): Boolean {
        val code = LinuxInputCodec.keyEventToEvdev(event)
        if (code <= 0) return false
        val action = event.action
        if (action != KeyEvent.ACTION_DOWN && action != KeyEvent.ACTION_UP) return false
        if (action == KeyEvent.ACTION_DOWN && event.repeatCount > 0) return true
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, 4)
        val ts = event.eventTime
        if (action == KeyEvent.ACTION_DOWN) {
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
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, 8)
        batch.add(LinuxInputCodec.EV_KEY, evdevCode, 1, ts).syn(ts)
        batch.add(LinuxInputCodec.EV_KEY, evdevCode, 0, ts).syn(ts)
        if (evdevCode !in stickyModifiers && stickyModifiers.isNotEmpty()) {
            releaseStickyModifiers(batch, ts)
        }
        send(batch)
    }

    fun toggleStickyModifier(evdevCode: Int): Boolean {
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, 2)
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
        callbacks.onStickyModifiersChanged(stickyModifiers.toSet())
        return active
    }

    fun isStickyModifierActive(evdevCode: Int): Boolean = evdevCode in stickyModifiers

    fun sendAsciiText(text: CharSequence) {
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, 32)
        for (ch in text) {
            val (code, shift) = LinuxInputCodec.asciiToEvdev(ch) ?: continue
            // Flush before appending if close to the 255-event SEQPACKET limit.
            if (batch.eventCount + stickyModifiers.size + 10 >
                LinuxInputCodec.MAX_EVENTS_PER_PACKET
            ) {
                send(batch)
            }
            val needShift = shift && LinuxInputCodec.KEY_LEFTSHIFT !in stickyModifiers
            if (needShift) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.KEY_LEFTSHIFT, 1, ts).syn(ts)
            }
            batch.add(LinuxInputCodec.EV_KEY, code, 1, ts).syn(ts)
            batch.add(LinuxInputCodec.EV_KEY, code, 0, ts).syn(ts)
            if (needShift) {
                batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.KEY_LEFTSHIFT, 0, ts).syn(ts)
            }
            if (stickyModifiers.isNotEmpty()) {
                releaseStickyModifiers(batch, ts)
            }
        }
        send(batch)
    }

    fun releaseAll() {
        val ts = clockMs()
        // 1. Keyboard device
        if (pressedKeys.isNotEmpty() || stickyModifiers.isNotEmpty()) {
            val kbdBatch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, pressedKeys.size + 2)
            for (code in pressedKeys) kbdBatch.add(LinuxInputCodec.EV_KEY, code, 0, ts)
            pressedKeys.clear()
            val hadSticky = stickyModifiers.isNotEmpty()
            stickyModifiers.clear()
            if (hadSticky) callbacks.onStickyModifiersChanged(emptySet())
            if (!kbdBatch.isEmpty) {
                kbdBatch.syn(ts)
                send(kbdBatch)
            }
        }

        // 2. Relative mouse device
        val relBatch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_REL_MOUSE, 8)
        if (lastRelMouseButtons != 0) {
            emitButtonDelta(relBatch, lastRelMouseButtons, 0, ts)
            lastRelMouseButtons = 0
        }
        for (btn in virtualButtons) relBatch.add(LinuxInputCodec.EV_KEY, btn, 0, ts)
        virtualButtons.clear()
        if (pointerGestures.virtualDragLocked) {
            pointerGestures.virtualDragLocked = false
            callbacks.onDragLockChanged(false)
        }
        if (!relBatch.isEmpty) {
            relBatch.syn(ts)
            send(relBatch)
        }

        // 3. Absolute mouse device
        if (lastAbsMouseButtons != 0) {
            val absBatch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_ABS_MOUSE, 8)
            emitButtonDelta(absBatch, lastAbsMouseButtons, 0, ts)
            lastAbsMouseButtons = 0
            if (!absBatch.isEmpty) {
                absBatch.syn(ts)
                send(absBatch)
            }
        }

        // 4. Active pointer gestures (sends on its own owning device) & Touchscreen
        pointerGestures.releaseActive(ts)
        val touchBatch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_TOUCH, 24)
        appendCancelTouches(touchBatch, ts)
        if (!touchBatch.isEmpty) {
            touchBatch.syn(ts)
            send(touchBatch)
        }
        wheelRemV = 0
        wheelRemH = 0
    }

    private fun handleMultitouch(
        action: Int,
        actionIndex: Int,
        ts: Long,
        points: Array<DisplayPointerGestureRecognizer.TouchPoint>,
    ): Boolean {
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_TOUCH, points.size * 4 + 6)
        when (action) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val p = points[actionIndex]
                val wasEmpty = activeTouchCount() == 0
                val slot = allocateTouchSlot(p.id)
                if (slot >= 0) {
                    val nx = pointerGestures.normX(p.x)
                    val ny = pointerGestures.normY(p.y)
                    val tid = allocTrackingId()
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, tid, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_POSITION_X, nx, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_POSITION_Y, ny, ts)
                    if (wasEmpty) {
                        primaryTouchSlot = slot
                        batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_TOUCH, 1, ts)
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_X, nx, ts)
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_Y, ny, ts)
                    }
                }
            }

            MotionEvent.ACTION_MOVE -> {
                var primaryX = -1
                var primaryY = -1
                for (p in points) {
                    val slot = findTouchSlot(p.id)
                    if (slot >= 0) {
                        val nx = pointerGestures.normX(p.x)
                        val ny = pointerGestures.normY(p.y)
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_POSITION_X, nx, ts)
                        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_POSITION_Y, ny, ts)
                        if (slot == primaryTouchSlot) {
                            primaryX = nx
                            primaryY = ny
                        }
                    }
                }
                if (primaryX >= 0) {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_X, primaryX, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_Y, primaryY, ts)
                }
            }

            MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_UP -> {
                val slot = findTouchSlot(points[actionIndex].id)
                if (slot >= 0) {
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                    batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, -1, ts)
                    touchSlots[slot] = -1
                    if (activeTouchCount() == 0) {
                        primaryTouchSlot = -1
                        batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_TOUCH, 0, ts)
                    } else if (slot == primaryTouchSlot) {
                        primaryTouchSlot = touchSlots.indexOfFirst { it != -1 }
                    }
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

    private fun handleMouseEvent(event: MotionEvent, captured: Boolean): Boolean {
        val ts = event.eventTime
        if (event.actionMasked == MotionEvent.ACTION_SCROLL) {
            val v = (
                event.getAxisValue(MotionEvent.AXIS_VSCROLL) *
                    LinuxInputCodec.WHEEL_HI_RES_STEP
                ).roundToInt()
            val h = (
                event.getAxisValue(MotionEvent.AXIS_HSCROLL) *
                    LinuxInputCodec.WHEEL_HI_RES_STEP
                ).roundToInt()
            if (v != 0 || h != 0) emitWheelEvents(v, h, ts)
            return true
        }

        val relative = captured || event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)
        val devIdx = if (relative) LinuxInputCodec.DEV_REL_MOUSE else LinuxInputCodec.DEV_ABS_MOUSE
        val batch = LinuxInputCodec.Batch(devIdx, 8)
        when (event.actionMasked) {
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
                    batch.add(
                        LinuxInputCodec.EV_ABS,
                        LinuxInputCodec.ABS_X,
                        pointerGestures.normX(event.x),
                        ts,
                    )
                    batch.add(
                        LinuxInputCodec.EV_ABS,
                        LinuxInputCodec.ABS_Y,
                        pointerGestures.normY(event.y),
                        ts,
                    )
                }
            }

            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP,
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE,
            -> if (!relative) {
                batch.add(
                    LinuxInputCodec.EV_ABS,
                    LinuxInputCodec.ABS_X,
                    pointerGestures.normX(event.x),
                    ts,
                )
                batch.add(
                    LinuxInputCodec.EV_ABS,
                    LinuxInputCodec.ABS_Y,
                    pointerGestures.normY(event.y),
                    ts,
                )
            }
        }
        val buttons = event.buttonState
        if (relative) {
            if (buttons != lastRelMouseButtons) {
                emitButtonDelta(batch, lastRelMouseButtons, buttons, ts)
                lastRelMouseButtons = buttons
            }
        } else if (buttons != lastAbsMouseButtons) {
            emitButtonDelta(batch, lastAbsMouseButtons, buttons, ts)
            lastAbsMouseButtons = buttons
        }
        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
        return true
    }

    private fun emitWheelEvents(deltaVHiRes: Int, deltaHHiRes: Int, ts: Long) {
        val batch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_REL_MOUSE, 6)
        if (deltaVHiRes != 0) {
            batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_WHEEL_HI_RES, deltaVHiRes, ts)
            wheelRemV += deltaVHiRes
            val ticks = wheelRemV / LinuxInputCodec.WHEEL_HI_RES_STEP
            if (ticks != 0) {
                wheelRemV -= ticks * LinuxInputCodec.WHEEL_HI_RES_STEP
                batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_WHEEL, ticks, ts)
            }
        }
        if (deltaHHiRes != 0) {
            batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_HWHEEL_HI_RES, deltaHHiRes, ts)
            wheelRemH += deltaHHiRes
            val ticks = wheelRemH / LinuxInputCodec.WHEEL_HI_RES_STEP
            if (ticks != 0) {
                wheelRemH -= ticks * LinuxInputCodec.WHEEL_HI_RES_STEP
                batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_HWHEEL, ticks, ts)
            }
        }
        if (!batch.isEmpty) {
            batch.syn(ts)
            send(batch)
        }
    }

    private fun cancelActiveGestures(ts: Long) {
        pointerGestures.releaseActive(ts)
        val touchBatch = LinuxInputCodec.Batch(LinuxInputCodec.DEV_TOUCH, 24)
        appendCancelTouches(touchBatch, ts)
        if (!touchBatch.isEmpty) {
            touchBatch.syn(ts)
            send(touchBatch)
        }
    }

    private fun emitButtonDelta(batch: LinuxInputCodec.Batch, prev: Int, next: Int, ts: Long) {
        for ((mask, btn) in MOUSE_BUTTON_MAP) {
            val was = (prev and mask) != 0
            val now = (next and mask) != 0
            if (was != now) batch.add(LinuxInputCodec.EV_KEY, btn, if (now) 1 else 0, ts)
        }
    }

    private fun releaseStickyModifiers(batch: LinuxInputCodec.Batch, ts: Long) {
        for (mod in stickyModifiers) {
            pressedKeys.remove(mod)
            batch.add(LinuxInputCodec.EV_KEY, mod, 0, ts)
        }
        stickyModifiers.clear()
        batch.syn(ts)
        callbacks.onStickyModifiersChanged(emptySet())
    }

    private fun appendCancelTouches(batch: LinuxInputCodec.Batch, ts: Long) {
        var hadAny = false
        for (slot in touchSlots.indices) {
            if (touchSlots[slot] != -1) {
                batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_SLOT, slot, ts)
                batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_MT_TRACKING_ID, -1, ts)
                touchSlots[slot] = -1
                hadAny = true
            }
        }
        if (hadAny) {
            primaryTouchSlot = -1
            batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_TOUCH, 0, ts)
        }
    }

    private fun activeTouchCount(): Int {
        var count = 0
        for (slot in touchSlots) {
            if (slot != -1) count++
        }
        return count
    }

    private fun allocTrackingId(): Int {
        val id = nextTrackingId
        nextTrackingId = if (nextTrackingId >= 65535) 1 else nextTrackingId + 1
        return id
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

    private fun isPointerSource(event: MotionEvent): Boolean =
        event.isFromSource(InputDevice.SOURCE_MOUSE) ||
            event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE) ||
            event.isFromSource(InputDevice.SOURCE_TOUCHPAD) ||
            event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE

    private fun send(batch: LinuxInputCodec.Batch) {
        if (!batch.isEmpty) emit(batch.toByteArray())
    }

    private object NoOpCallbacks : Callbacks

    private companion object {
        val MOUSE_BUTTON_MAP = arrayOf(
            MotionEvent.BUTTON_PRIMARY to LinuxInputCodec.BTN_LEFT,
            MotionEvent.BUTTON_SECONDARY to LinuxInputCodec.BTN_RIGHT,
            MotionEvent.BUTTON_TERTIARY to LinuxInputCodec.BTN_MIDDLE,
            MotionEvent.BUTTON_BACK to LinuxInputCodec.BTN_SIDE,
            MotionEvent.BUTTON_FORWARD to LinuxInputCodec.BTN_EXTRA,
        )
    }
}
