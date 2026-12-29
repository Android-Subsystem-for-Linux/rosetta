package com.github.asl.rosetta.graphics.controls

import android.view.MotionEvent
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.AwaitPointerEventScope
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import com.github.asl.rosetta.graphics.R

/**
 * Wraps companion edge control bars (top status pill and ExpressKeys rail) to dim chrome while
 * OLED dim mode is active and intercept accidental edge touches to wake controls cleanly without
 * triggering underlying actions. Must never wrap the central touchpad/drawing surface.
 */
internal object OledDimWakeBox {
    private const val DEFAULT_DIMMED_ALPHA = 0.18f
    private const val ALPHA_ANIM_MS = 220
    private const val FLAG_CANCELED = 0x20
    private const val RAW_TOOL_TYPE_PALM = 5

    @Composable
    fun Content(
        dimmed: Boolean,
        onWake: () -> Unit,
        modifier: Modifier = Modifier,
        dimmedAlpha: Float = DEFAULT_DIMMED_ALPHA,
        content: @Composable BoxScope.() -> Unit,
    ) {
        val alphaState = animateFloatAsState(
            targetValue = if (dimmed) dimmedAlpha else 1f,
            animationSpec = tween(durationMillis = ALPHA_ANIM_MS),
            label = "oled_dim_alpha",
        )
        val latestOnWake by rememberUpdatedState(onWake)

        // Attach pointer/semantics interceptors only while dimmed so non-clickable areas
        // (such as the status pill) continue passing touches straight through to mSurfaceView
        // when awake, and TalkBack cannot bypass dimmed child actions.
        val dimModifier = if (dimmed) {
            val wakeCd = stringResource(R.string.display_companion_wake_cd)
            Modifier
                .clearAndSetSemantics {
                    contentDescription = wakeCd
                    onClick(label = wakeCd) {
                        latestOnWake()
                        true
                    }
                }
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        awaitWakeLoop { latestOnWake() }
                    }
                }
        } else {
            Modifier
        }

        Box(
            modifier = modifier
                .then(dimModifier)
                .graphicsLayer { alpha = alphaState.value },
            content = content,
        )
    }

    private suspend fun AwaitPointerEventScope.awaitWakeLoop(onWake: () -> Unit) {
        var downValid = false
        while (true) {
            val event = awaitPointerEvent(PointerEventPass.Initial)
            val motion = event.motionEvent
            if (motion == null) {
                downValid = false
                continue
            }
            when (motion.actionMasked) {
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                -> continue

                MotionEvent.ACTION_DOWN -> {
                    downValid = !hasAnyPalmPointer(motion)
                }

                MotionEvent.ACTION_POINTER_DOWN,
                MotionEvent.ACTION_MOVE,
                -> {
                    if (hasAnyPalmPointer(motion)) downValid = false
                }

                MotionEvent.ACTION_CANCEL -> {
                    downValid = false
                }

                MotionEvent.ACTION_UP -> {
                    val canceled = (motion.flags and FLAG_CANCELED) != 0
                    val palm = isPalmPointer(motion, motion.actionIndex)
                    val shouldWake = downValid && !canceled && !palm
                    downValid = false
                    if (shouldWake) onWake()
                }
            }
            event.changes.forEach { it.consume() }
        }
    }

    private fun isPalmPointer(event: MotionEvent, pointerIndex: Int): Boolean =
        pointerIndex in 0 until event.pointerCount &&
            event.getToolType(pointerIndex) == RAW_TOOL_TYPE_PALM

    private fun hasAnyPalmPointer(event: MotionEvent): Boolean {
        for (i in 0 until event.pointerCount) {
            if (event.getToolType(i) == RAW_TOOL_TYPE_PALM) return true
        }
        return false
    }
}
