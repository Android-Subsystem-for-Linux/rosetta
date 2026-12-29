package com.github.asl.rosetta.graphics.controls

import android.view.MotionEvent
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInteropFilter
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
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

    private class WakeTracker {
        var downValid: Boolean = false
    }

    @OptIn(ExperimentalComposeUiApi::class)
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
        val tracker = remember { WakeTracker() }
        val latestOnWake by rememberUpdatedState(onWake)
        LaunchedEffect(dimmed) {
            if (!dimmed) tracker.downValid = false
        }

        Box(modifier = modifier) {
            Box(
                modifier = Modifier.graphicsLayer { alpha = alphaState.value },
                content = content,
            )
            if (dimmed) {
                val wakeCd = stringResource(R.string.display_companion_wake_cd)
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .semantics {
                            contentDescription = wakeCd
                            onClick(label = wakeCd) {
                                latestOnWake()
                                true
                            }
                        }
                        .pointerInteropFilter { event ->
                            handleDimEvent(event, tracker, latestOnWake)
                        },
                )
            }
        }
    }

    private fun handleDimEvent(
        event: MotionEvent,
        tracker: WakeTracker,
        onWake: () -> Unit,
    ): Boolean = when (event.actionMasked) {
        MotionEvent.ACTION_HOVER_ENTER,
        MotionEvent.ACTION_HOVER_MOVE,
        MotionEvent.ACTION_HOVER_EXIT,
        -> false

        MotionEvent.ACTION_DOWN -> {
            tracker.downValid = !hasAnyPalmPointer(event)
            true
        }

        MotionEvent.ACTION_POINTER_DOWN,
        MotionEvent.ACTION_MOVE,
        -> {
            if (hasAnyPalmPointer(event)) tracker.downValid = false
            true
        }

        MotionEvent.ACTION_CANCEL -> {
            tracker.downValid = false
            true
        }

        MotionEvent.ACTION_UP -> {
            val canceled = (event.flags and FLAG_CANCELED) != 0
            val palm = isPalmPointer(event, event.actionIndex)
            val shouldWake = tracker.downValid && !canceled && !palm
            tracker.downValid = false
            if (shouldWake) onWake()
            true
        }

        else -> true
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
