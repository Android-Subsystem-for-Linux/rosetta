package com.github.asl.rosetta.display

import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.runtime.State
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.core.graphics.Insets
import kotlin.math.hypot

/** Shared pointer modifiers and safe-area clamping math for Compose display overlays. */
internal object DisplayModifiers {
    data class OverlayBounds(val minX: Float, val maxX: Float, val minY: Float, val maxY: Float) {
        fun xAt(fraction: Float): Float =
            (minX + (maxX - minX) * fraction.coerceIn(0f, 1f)).coerceIn(minX, maxX)

        fun yAt(fraction: Float): Float =
            (minY + (maxY - minY) * fraction.coerceIn(0f, 1f)).coerceIn(minY, maxY)

        fun xFraction(x: Float): Float =
            ((x - minX) / (maxX - minX).coerceAtLeast(1f)).coerceIn(0f, 1f)

        fun yFraction(y: Float): Float =
            ((y - minY) / (maxY - minY).coerceAtLeast(1f)).coerceIn(0f, 1f)

        companion object {
            fun compute(
                parentWidthPx: Int,
                parentHeightPx: Int,
                itemWidthPx: Float,
                itemHeightPx: Float,
                safeInsets: Insets,
                marginPx: Float,
            ): OverlayBounds {
                val minX = safeInsets.left + marginPx
                val maxX = (parentWidthPx - safeInsets.right - itemWidthPx - marginPx)
                    .coerceAtLeast(minX)
                val minY = safeInsets.top + marginPx
                val maxY = (parentHeightPx - safeInsets.bottom - itemHeightPx - marginPx)
                    .coerceAtLeast(minY)
                return OverlayBounds(minX = minX, maxX = maxX, minY = minY, maxY = maxY)
            }
        }
    }

    data class OverlayDragCallbacks(
        val bounds: OverlayBounds,
        val startX: Float,
        val startY: Float,
        val onPressChanged: (Boolean) -> Unit = {},
        val onDraggingChanged: (Boolean) -> Unit,
        val onDrag: (x: Float, y: Float) -> Unit,
        val onDragEnd: (x: Float, y: Float) -> Unit,
        val onTap: (() -> Unit)? = null,
    )

    /** Swallows all pointer events so touches on full-screen overlays cannot reach views underneath. */
    fun Modifier.consumeAllTouches(): Modifier = pointerInput(Unit) {
        awaitPointerEventScope {
            while (true) {
                awaitPointerEvent().changes.forEach { it.consume() }
            }
        }
    }

    /**
     * Safe-area-clamped 2D overlay drag gesture. With [dragSlopPx] <= 0, drags immediately on
     * finger down; with [dragSlopPx] > 0, treats gestures within slop as taps via [OverlayDragCallbacks.onTap].
     */
    fun Modifier.clampedOverlayDrag(
        latest: State<OverlayDragCallbacks>,
        dragSlopPx: Float = 0f,
    ): Modifier = pointerInput(dragSlopPx) {
        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false)
            down.consume()
            latest.value.onPressChanged(true)
            var curX = latest.value.startX
            var curY = latest.value.startY
            var totalDx = 0f
            var totalDy = 0f
            var moved = dragSlopPx <= 0f
            if (moved) {
                latest.value.onDraggingChanged(true)
                latest.value.onDrag(curX, curY)
            }
            try {
                while (true) {
                    val event = awaitPointerEvent()
                    val change = event.changes.firstOrNull { it.id == down.id } ?: break
                    if (!change.pressed) {
                        change.consume()
                        break
                    }
                    val delta = change.position - change.previousPosition
                    totalDx += delta.x
                    totalDy += delta.y
                    if (!moved && hypot(totalDx, totalDy) > dragSlopPx) {
                        moved = true
                        latest.value.onDraggingChanged(true)
                    }
                    if (moved) {
                        change.consume()
                        val b = latest.value.bounds
                        curX = (curX + delta.x).coerceIn(b.minX, b.maxX)
                        curY = (curY + delta.y).coerceIn(b.minY, b.maxY)
                        latest.value.onDrag(curX, curY)
                    }
                }
            } finally {
                latest.value.onPressChanged(false)
                latest.value.onDraggingChanged(false)
            }
            if (moved) {
                latest.value.onDragEnd(curX, curY)
            } else {
                latest.value.onTap?.invoke()
            }
        }
    }
}
