package com.github.asl.rosetta.ui

import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.runtime.withFrameNanos

/** Shared easing curves and frame-driven animation helpers across dashboard and display UIs. */
internal object UiMotion {
    val STANDARD = CubicBezierEasing(0.2f, 0f, 0f, 1f)
    val EMPHASIZED_DECELERATE = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)

    suspend fun animateDuration(durationMs: Long, onFrame: (ms: Float) -> Unit) {
        if (durationMs <= 0L) {
            onFrame(0f)
            return
        }
        val target = durationMs.toFloat()
        onFrame(0f)
        var startNanos = Long.MIN_VALUE
        while (true) {
            val elapsedMs = withFrameNanos { frameNanos ->
                if (startNanos == Long.MIN_VALUE) {
                    startNanos = frameNanos
                    0f
                } else {
                    (frameNanos - startNanos) / 1_000_000f
                }
            }
            val clamped = elapsedMs.coerceAtMost(target)
            onFrame(clamped)
            if (clamped >= target) break
        }
    }

    fun phase(value: Float, from: Float, to: Float): Float =
        ((value - from) / (to - from)).coerceIn(0f, 1f)
}
