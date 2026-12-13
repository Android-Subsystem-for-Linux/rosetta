package com.github.rosetta.sys.display

import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * Mobile remote-desktop gesture recognizer for [DisplayInputBridge].
 *
 * Handles relative trackpad (`TOUCHPAD` -> `DEV_REL_MOUSE`) and direct touch-as-mouse
 * (`TOUCH_POINTER` -> `DEV_ABS_MOUSE` for cursor/buttons, `DEV_REL_MOUSE` for scroll):
 * tap-slop cursor freeze, sub-pixel relative accumulation with velocity acceleration,
 * double-tap-and-hold drag, long-press and 2-finger tap right-click, 2-finger scroll
 * (emitting both hi-res and legacy wheel ticks) and focal-point pinch-to-zoom/pan,
 * and 3-finger keyboard toggle.
 */
internal class DisplayPointerGestureRecognizer(
    private val sendBatch: (LinuxInputCodec.Batch) -> Unit,
    private val emitWheel: (deltaVHiRes: Int, deltaHHiRes: Int, ts: Long) -> Unit,
    private val callbacks: DisplayInputBridge.Callbacks,
    private val clockMs: () -> Long,
) {
    internal data class TouchPoint(val id: Int, val x: Float, val y: Float)

    private enum class Phase {
        IDLE,
        ONE_PENDING,
        ONE_MOVING,
        ONE_DOUBLE_DRAG,
        LONG_PRESSED,
        TWO_PENDING,
        TWO_SCROLLING,
        TWO_ZOOMING,
        THREE_PENDING,
        WAIT_ALL_UP,
    }

    var sensitivity: Float = 1.0f
    var naturalScroll: Boolean = true
    var density: Float = 2.75f
    var viewWidth: Int = 1
    var viewHeight: Int = 1
    var virtualDragLocked: Boolean = false

    var viewportZoom: Float = 1.0f
        private set
    var viewportPanX: Float = 0.0f
        private set
    var viewportPanY: Float = 0.0f
        private set

    private var phase = Phase.IDLE
    private var longPressScheduled = false
    private var gestureLeftDown = false
    private var gestureLeftDevice = LinuxInputCodec.DEV_REL_MOUSE
    private var downTime = 0L
    private var startX = 0f
    private var startY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var lastMoveTime = 0L
    private var relRemX = 0f
    private var relRemY = 0f

    private var lastLeftTapTime = 0L
    private var lastLeftTapX = 0f
    private var lastLeftTapY = 0f

    private var multiDownTime = 0L
    private var twoStartCx = 0f
    private var twoStartCy = 0f
    private var twoLastCx = 0f
    private var twoLastCy = 0f
    private var twoStartSpan = 0f
    private var twoLastSpan = 0f
    private var scrollAccumX = 0f
    private var scrollAccumY = 0f

    fun process(
        mode: DisplayInputBridge.TouchMode,
        action: Int,
        actionIndex: Int,
        ts: Long,
        points: Array<TouchPoint>,
    ): Boolean {
        val devIdx = pointerDeviceFor(mode)
        val batch = LinuxInputCodec.Batch(devIdx, 8)
        when (action) {
            MotionEvent.ACTION_DOWN -> handlePrimaryDown(mode, points[0], ts, batch)

            MotionEvent.ACTION_POINTER_DOWN -> handleSecondaryDown(points, ts)

            MotionEvent.ACTION_MOVE -> handleMove(mode, points, ts, batch)

            MotionEvent.ACTION_POINTER_UP -> handleSecondaryUp(points, actionIndex)

            MotionEvent.ACTION_UP -> handlePrimaryUp(mode, points[0], ts, batch)

            MotionEvent.ACTION_CANCEL -> {
                cancelLongPress()
                releaseGestureLeftIfHeld(ts)
                resetState()
            }

            else -> return false
        }
        sendBatch(batch)
        return true
    }

    fun resetViewport() {
        updateViewport(1.0f, 0.0f, 0.0f)
    }

    fun setViewportZoom(zoom: Float) {
        val target = zoom.coerceIn(1.0f, MAX_VIEWPORT_ZOOM)
        if (target <= ZOOM_ACTIVE_EPS) {
            updateViewport(1.0f, 0.0f, 0.0f)
            return
        }
        val centerX = viewportPanX + 0.5f / viewportZoom
        val centerY = viewportPanY + 0.5f / viewportZoom
        updateViewport(target, centerX - 0.5f / target, centerY - 0.5f / target)
    }

    fun releaseActive(ts: Long) {
        cancelLongPress()
        releaseGestureLeftIfHeld(ts)
        resetState()
    }

    fun normX(x: Float): Int {
        val norm = viewportPanX + (x / viewWidth.coerceAtLeast(1)) / viewportZoom
        return (norm * LinuxInputCodec.ABS_MAX).roundToInt().coerceIn(0, LinuxInputCodec.ABS_MAX)
    }

    fun normY(y: Float): Int {
        val norm = viewportPanY + (y / viewHeight.coerceAtLeast(1)) / viewportZoom
        return (norm * LinuxInputCodec.ABS_MAX).roundToInt().coerceIn(0, LinuxInputCodec.ABS_MAX)
    }

    private fun pointerDeviceFor(mode: DisplayInputBridge.TouchMode): Int = when (mode) {
        DisplayInputBridge.TouchMode.TOUCH_POINTER -> LinuxInputCodec.DEV_ABS_MOUSE

        DisplayInputBridge.TouchMode.TOUCHPAD, DisplayInputBridge.TouchMode.MULTITOUCH ->
            LinuxInputCodec.DEV_REL_MOUSE
    }

    private fun handlePrimaryDown(
        mode: DisplayInputBridge.TouchMode,
        p: TouchPoint,
        ts: Long,
        batch: LinuxInputCodec.Batch,
    ) {
        cancelLongPress()
        downTime = ts
        startX = p.x
        startY = p.y
        lastX = p.x
        lastY = p.y
        lastMoveTime = ts
        relRemX = 0f
        relRemY = 0f
        scrollAccumX = 0f
        scrollAccumY = 0f

        val withinDoubleTap = mode == DisplayInputBridge.TouchMode.TOUCHPAD &&
            !virtualDragLocked &&
            (ts - lastLeftTapTime) <= DOUBLE_TAP_WINDOW_MS &&
            hypot(p.x - lastLeftTapX, p.y - lastLeftTapY) <= DOUBLE_TAP_SLOP_DP * pxPerDp()
        if (withinDoubleTap) {
            phase = Phase.ONE_DOUBLE_DRAG
            pressGestureLeft(batch, ts)
            return
        }

        phase = Phase.ONE_PENDING
        val targetX = p.x
        val targetY = p.y
        if (!virtualDragLocked) {
            longPressScheduled = true
            callbacks.onTouchVisual(
                DisplayInputBridge.TouchVisual.LONG_PRESS_START,
                targetX,
                targetY,
            )
            callbacks.onScheduleLongPress(LONG_PRESS_MS) {
                longPressScheduled = false
                if (phase == Phase.ONE_PENDING) {
                    fireLongPressRightClick(mode, targetX, targetY)
                }
            }
        }
    }

    private fun fireLongPressRightClick(mode: DisplayInputBridge.TouchMode, x: Float, y: Float) {
        phase = Phase.LONG_PRESSED
        val ts = clockMs()
        val batch = LinuxInputCodec.Batch(pointerDeviceFor(mode), 8)
        if (mode == DisplayInputBridge.TouchMode.TOUCH_POINTER) {
            emitAbsoluteMove(batch, x, y, ts)
        }
        emitClick(batch, LinuxInputCodec.BTN_RIGHT, ts)
        sendBatch(batch)
        callbacks.onTouchVisual(DisplayInputBridge.TouchVisual.RIGHT_CLICK, x, y)
        callbacks.onGestureFeedback(DisplayInputBridge.GestureFeedback.RIGHT_CLICK)
    }

    private fun handleSecondaryDown(points: Array<TouchPoint>, ts: Long) {
        cancelLongPress()
        if (phase == Phase.ONE_DOUBLE_DRAG || phase == Phase.LONG_PRESSED) return
        if (points.size >= 3) {
            if (phase == Phase.ONE_PENDING || phase == Phase.TWO_PENDING) {
                phase = Phase.THREE_PENDING
                multiDownTime = ts
                twoStartCx = centroidX(points)
                twoStartCy = centroidY(points)
            } else {
                phase = Phase.WAIT_ALL_UP
            }
            return
        }
        releaseGestureLeftIfHeld(ts)
        phase = Phase.TWO_PENDING
        multiDownTime = ts
        val cx = centroidX(points)
        val cy = centroidY(points)
        val span = pointerSpan(points)
        twoStartCx = cx
        twoStartCy = cy
        twoLastCx = cx
        twoLastCy = cy
        twoStartSpan = span
        twoLastSpan = span
        scrollAccumX = 0f
        scrollAccumY = 0f
    }

    private fun handleMove(
        mode: DisplayInputBridge.TouchMode,
        points: Array<TouchPoint>,
        ts: Long,
        batch: LinuxInputCodec.Batch,
    ) {
        when (phase) {
            Phase.ONE_PENDING -> handleOneFingerPendingMove(mode, points[0], ts, batch)

            Phase.ONE_MOVING, Phase.ONE_DOUBLE_DRAG ->
                handleOneFingerActiveMove(mode, points[0], ts, batch)

            Phase.TWO_PENDING -> handleTwoFingerPendingMove(points)

            Phase.TWO_SCROLLING -> if (points.size >= 2) handleTwoFingerScroll(points, ts)

            Phase.TWO_ZOOMING -> if (points.size >= 2) handleTwoFingerZoom(points)

            Phase.THREE_PENDING -> {
                val moved = hypot(centroidX(points) - twoStartCx, centroidY(points) - twoStartCy)
                if (moved > THREE_FINGER_SLOP_DP * pxPerDp()) phase = Phase.WAIT_ALL_UP
            }

            Phase.IDLE, Phase.LONG_PRESSED, Phase.WAIT_ALL_UP -> Unit
        }
    }

    private fun handleOneFingerPendingMove(
        mode: DisplayInputBridge.TouchMode,
        p: TouchPoint,
        ts: Long,
        batch: LinuxInputCodec.Batch,
    ) {
        if (hypot(p.x - startX, p.y - startY) <= TAP_SLOP_DP * pxPerDp()) return
        cancelLongPress()
        phase = Phase.ONE_MOVING
        lastX = p.x
        lastY = p.y
        lastMoveTime = ts
        if (mode == DisplayInputBridge.TouchMode.TOUCH_POINTER) {
            emitAbsoluteMove(batch, startX, startY, ts)
            if (!virtualDragLocked) pressGestureLeft(batch, ts)
            emitAbsoluteMove(batch, p.x, p.y, ts)
        }
    }

    private fun handleOneFingerActiveMove(
        mode: DisplayInputBridge.TouchMode,
        p: TouchPoint,
        ts: Long,
        batch: LinuxInputCodec.Batch,
    ) {
        if (mode == DisplayInputBridge.TouchMode.TOUCH_POINTER) {
            emitAbsoluteMove(batch, p.x, p.y, ts)
            lastX = p.x
            lastY = p.y
            lastMoveTime = ts
            return
        }
        val dx = p.x - lastX
        val dy = p.y - lastY
        val dtMs = (ts - lastMoveTime).coerceIn(4L, 50L)
        lastX = p.x
        lastY = p.y
        lastMoveTime = ts

        val d = pxPerDp()
        val speedDpPerSec = (hypot(dx, dy) / d) * (1000f / dtMs)
        val gain = BASE_POINTER_GAIN *
            sensitivity *
            pointerAcceleration(speedDpPerSec) /
            sqrt(viewportZoom)
        relRemX += (dx / d) * gain
        relRemY += (dy / d) * gain
        val rx = relRemX.toInt()
        val ry = relRemY.toInt()
        relRemX -= rx
        relRemY -= ry
        if (rx != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_X, rx, ts)
        if (ry != 0) batch.add(LinuxInputCodec.EV_REL, LinuxInputCodec.REL_Y, ry, ts)
        if (!batch.isEmpty) batch.syn(ts)
    }

    private fun handleTwoFingerPendingMove(points: Array<TouchPoint>) {
        val d = pxPerDp()
        if (points.size < 2) {
            if (hypot(points[0].x - twoStartCx, points[0].y - twoStartCy) > TAP_SLOP_DP * d) {
                phase = Phase.WAIT_ALL_UP
            }
            return
        }
        val cx = centroidX(points)
        val cy = centroidY(points)
        val span = pointerSpan(points)
        val spanDelta = abs(span - twoStartSpan)
        val centroidDelta = hypot(cx - twoStartCx, cy - twoStartCy)

        if (viewportZoom > ZOOM_ACTIVE_EPS) {
            if (spanDelta > ZOOM_RESUME_SLOP_DP * d || centroidDelta > SCROLL_SLOP_DP * d) {
                phase = Phase.TWO_ZOOMING
                twoLastCx = cx
                twoLastCy = cy
                twoLastSpan = span.coerceAtLeast(MIN_SPAN_PX)
            }
            return
        }

        if (spanDelta > PINCH_SLOP_DP * d && spanDelta > centroidDelta * 0.65f) {
            phase = Phase.TWO_ZOOMING
            twoLastCx = cx
            twoLastCy = cy
            twoLastSpan = span.coerceAtLeast(MIN_SPAN_PX)
        } else if (centroidDelta > SCROLL_SLOP_DP * d) {
            phase = Phase.TWO_SCROLLING
            twoLastCx = cx
            twoLastCy = cy
        }
    }

    private fun handleTwoFingerScroll(points: Array<TouchPoint>, ts: Long) {
        val cx = centroidX(points)
        val cy = centroidY(points)
        val dx = cx - twoLastCx
        val dy = cy - twoLastCy
        twoLastCx = cx
        twoLastCy = cy

        val dir = if (naturalScroll) 1f else -1f
        scrollAccumX += dx * dir
        scrollAccumY += dy * dir
        val hiResPerPx = LinuxInputCodec.WHEEL_HI_RES_STEP / (SCROLL_DP_PER_NOTCH * pxPerDp())
        val stepV = (scrollAccumY * hiResPerPx).toInt()
        val stepH = (-scrollAccumX * hiResPerPx).toInt()
        if (stepV != 0) scrollAccumY -= stepV / hiResPerPx
        if (stepH != 0) scrollAccumX += stepH / hiResPerPx
        if (stepV != 0 || stepH != 0) {
            emitWheel(stepV, stepH, ts)
        }
    }

    private fun handleTwoFingerZoom(points: Array<TouchPoint>) {
        val cx = centroidX(points)
        val cy = centroidY(points)
        val curSpan = pointerSpan(points).coerceAtLeast(MIN_SPAN_PX)
        val prevSpan = twoLastSpan.coerceAtLeast(MIN_SPAN_PX)
        val w = viewWidth.coerceAtLeast(1).toFloat()
        val h = viewHeight.coerceAtLeast(1).toFloat()

        val anchorX = viewportPanX + (twoLastCx / w) / viewportZoom
        val anchorY = viewportPanY + (twoLastCy / h) / viewportZoom
        val rawZoom = (viewportZoom * (curSpan / prevSpan)).coerceIn(1.0f, MAX_VIEWPORT_ZOOM)
        val nextZoom = if (rawZoom < ZOOM_SNAP_EPS) 1.0f else rawZoom
        val maxPan = (1.0f - 1.0f / nextZoom).coerceAtLeast(0.0f)
        val nextPanX = (anchorX - (cx / w) / nextZoom).coerceIn(0.0f, maxPan)
        val nextPanY = (anchorY - (cy / h) / nextZoom).coerceIn(0.0f, maxPan)

        twoLastCx = cx
        twoLastCy = cy
        twoLastSpan = curSpan
        updateViewport(nextZoom, nextPanX, nextPanY)
    }

    private fun handleSecondaryUp(points: Array<TouchPoint>, actionIndex: Int) {
        if (phase == Phase.TWO_SCROLLING || phase == Phase.TWO_ZOOMING) {
            if (points.size - 1 < 2) {
                phase = Phase.WAIT_ALL_UP
            } else {
                twoLastCx = centroidX(points, excludeIndex = actionIndex)
                twoLastCy = centroidY(points, excludeIndex = actionIndex)
            }
        }
    }

    private fun handlePrimaryUp(
        mode: DisplayInputBridge.TouchMode,
        p: TouchPoint,
        ts: Long,
        batch: LinuxInputCodec.Batch,
    ) {
        cancelLongPress()
        when (phase) {
            Phase.ONE_PENDING -> {
                if ((ts - downTime) <= TAP_TIMEOUT_MS && !virtualDragLocked) {
                    if (mode == DisplayInputBridge.TouchMode.TOUCH_POINTER) {
                        emitAbsoluteMove(batch, p.x, p.y, ts)
                    }
                    emitClick(batch, LinuxInputCodec.BTN_LEFT, ts)
                    callbacks.onTouchVisual(DisplayInputBridge.TouchVisual.TAP, p.x, p.y)
                    lastLeftTapTime = ts
                    lastLeftTapX = p.x
                    lastLeftTapY = p.y
                }
            }

            Phase.ONE_DOUBLE_DRAG -> {
                releaseGestureLeftIfHeld(ts)
                lastLeftTapTime = 0L
            }

            Phase.ONE_MOVING -> releaseGestureLeftIfHeld(ts)

            Phase.TWO_PENDING -> {
                if ((ts - multiDownTime) <= TWO_FINGER_TAP_TIMEOUT_MS) {
                    if (mode == DisplayInputBridge.TouchMode.TOUCH_POINTER) {
                        emitAbsoluteMove(batch, twoStartCx, twoStartCy, ts)
                    }
                    emitClick(batch, LinuxInputCodec.BTN_RIGHT, ts)
                    callbacks.onTouchVisual(
                        DisplayInputBridge.TouchVisual.RIGHT_CLICK,
                        twoStartCx,
                        twoStartCy,
                    )
                    callbacks.onGestureFeedback(DisplayInputBridge.GestureFeedback.RIGHT_CLICK)
                }
            }

            Phase.THREE_PENDING -> {
                if ((ts - multiDownTime) <= THREE_FINGER_TAP_TIMEOUT_MS) {
                    callbacks.onThreeFingerTap()
                }
            }

            Phase.IDLE, Phase.LONG_PRESSED, Phase.TWO_SCROLLING, Phase.TWO_ZOOMING,
            Phase.WAIT_ALL_UP,
            -> Unit
        }
        resetState()
    }

    private fun updateViewport(zoom: Float, panX: Float, panY: Float) {
        val nextZoom = zoom.coerceIn(1.0f, MAX_VIEWPORT_ZOOM)
        val maxPan = (1.0f - 1.0f / nextZoom).coerceAtLeast(0.0f)
        val nextPanX = if (nextZoom <= ZOOM_ACTIVE_EPS) 0.0f else panX.coerceIn(0.0f, maxPan)
        val nextPanY = if (nextZoom <= ZOOM_ACTIVE_EPS) 0.0f else panY.coerceIn(0.0f, maxPan)
        if (nextZoom == viewportZoom && nextPanX == viewportPanX && nextPanY == viewportPanY) return
        viewportZoom = nextZoom
        viewportPanX = nextPanX
        viewportPanY = nextPanY
        callbacks.onViewportChanged(nextZoom, nextPanX, nextPanY)
    }

    private fun emitAbsoluteMove(batch: LinuxInputCodec.Batch, x: Float, y: Float, ts: Long) {
        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_X, normX(x), ts)
        batch.add(LinuxInputCodec.EV_ABS, LinuxInputCodec.ABS_Y, normY(y), ts)
        batch.syn(ts)
    }

    private fun emitClick(batch: LinuxInputCodec.Batch, button: Int, ts: Long) {
        batch.add(LinuxInputCodec.EV_KEY, button, 1, ts).syn(ts)
        batch.add(LinuxInputCodec.EV_KEY, button, 0, ts).syn(ts)
    }

    private fun pressGestureLeft(batch: LinuxInputCodec.Batch, ts: Long) {
        if (!gestureLeftDown) {
            gestureLeftDown = true
            gestureLeftDevice = batch.deviceIdx
            batch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 1, ts).syn(ts)
        }
    }

    private fun releaseGestureLeftIfHeld(ts: Long) {
        if (gestureLeftDown) {
            gestureLeftDown = false
            val relBatch = LinuxInputCodec.Batch(gestureLeftDevice, 2)
            relBatch.add(LinuxInputCodec.EV_KEY, LinuxInputCodec.BTN_LEFT, 0, ts).syn(ts)
            sendBatch(relBatch)
        }
    }

    private fun cancelLongPress() {
        callbacks.onCancelLongPress()
        if (longPressScheduled) {
            longPressScheduled = false
            callbacks.onTouchVisual(
                DisplayInputBridge.TouchVisual.LONG_PRESS_CANCEL,
                startX,
                startY,
            )
        }
    }

    private fun resetState() {
        phase = Phase.IDLE
        relRemX = 0f
        relRemY = 0f
        scrollAccumX = 0f
        scrollAccumY = 0f
    }

    private fun pxPerDp(): Float = density.coerceAtLeast(1.0f)

    private fun centroidX(points: Array<TouchPoint>, excludeIndex: Int = -1): Float {
        var sum = 0f
        var count = 0
        for (i in points.indices) {
            if (i != excludeIndex) {
                sum += points[i].x
                count++
            }
        }
        return if (count > 0) sum / count else 0f
    }

    private fun centroidY(points: Array<TouchPoint>, excludeIndex: Int = -1): Float {
        var sum = 0f
        var count = 0
        for (i in points.indices) {
            if (i != excludeIndex) {
                sum += points[i].y
                count++
            }
        }
        return if (count > 0) sum / count else 0f
    }

    private fun pointerSpan(points: Array<TouchPoint>): Float =
        if (points.size >= 2) hypot(points[1].x - points[0].x, points[1].y - points[0].y) else 0f

    private companion object {
        const val TAP_TIMEOUT_MS = 260L
        const val TWO_FINGER_TAP_TIMEOUT_MS = 280L
        const val THREE_FINGER_TAP_TIMEOUT_MS = 320L
        const val DOUBLE_TAP_WINDOW_MS = 300L
        const val LONG_PRESS_MS = 420L

        const val TAP_SLOP_DP = 10f
        const val DOUBLE_TAP_SLOP_DP = 32f
        const val SCROLL_SLOP_DP = 9f
        const val PINCH_SLOP_DP = 14f
        const val ZOOM_RESUME_SLOP_DP = 10f
        const val THREE_FINGER_SLOP_DP = 18f
        const val SCROLL_DP_PER_NOTCH = 26f
        const val BASE_POINTER_GAIN = 1.6f
        const val MIN_SPAN_PX = 16f
        const val MAX_VIEWPORT_ZOOM = 4.0f
        const val ZOOM_ACTIVE_EPS = 1.02f
        const val ZOOM_SNAP_EPS = 1.03f

        fun pointerAcceleration(speedDpPerSec: Float): Float = when {
            speedDpPerSec <= 120f -> 0.70f
            speedDpPerSec <= 500f -> 0.70f + ((speedDpPerSec - 120f) / 380f) * 0.65f
            speedDpPerSec <= 1600f -> 1.35f + ((speedDpPerSec - 500f) / 1100f) * 1.25f
            else -> 2.60f
        }
    }
}
