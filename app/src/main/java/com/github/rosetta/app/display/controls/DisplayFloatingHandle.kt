package com.github.rosetta.app.display.controls

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.rosetta.app.R
import com.github.rosetta.app.ui.theme.RosettaTheme
import kotlin.math.hypot
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/**
 * 2D draggable, edge-snapping floating handle with idle edge-peek semi-hiding, inspired by
 * mobile remote-desktop clients (ToDesk / Sunlogin / RustDesk).
 */
internal object DisplayFloatingHandle {
    private val HANDLE_SIZE = 44.dp
    private val EDGE_MARGIN = 10.dp
    private const val DRAG_SLOP_DP = 7f
    private const val IDLE_DELAY_MS = 2_500L
    private const val IDLE_ALPHA = 0.56f
    private const val PEEK_HIDE_RATIO = 0.22f

    @Composable
    fun Content(
        parentWidthPx: Int,
        parentHeightPx: Int,
        safeInsets: Insets,
        dockedRight: Boolean,
        yFraction: Float,
        edgePeekEnabled: Boolean,
        hasActiveIndicator: Boolean,
        onTap: () -> Unit,
        onPositionSettled: (onRight: Boolean, yFraction: Float) -> Unit,
        modifier: Modifier = Modifier,
    ) {
        if (parentWidthPx <= 0 || parentHeightPx <= 0) return
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val haptic = LocalHapticFeedback.current
        val sizePx = with(density) { HANDLE_SIZE.toPx() }
        val edgeMarginPx = with(density) { EDGE_MARGIN.toPx() }
        val dragSlopPx = DRAG_SLOP_DP * density.density

        val minX = safeInsets.left + edgeMarginPx
        val maxX = (parentWidthPx - safeInsets.right - sizePx - edgeMarginPx).coerceAtLeast(minX)
        val minY = safeInsets.top + edgeMarginPx
        val maxY = (parentHeightPx - safeInsets.bottom - sizePx - edgeMarginPx).coerceAtLeast(minY)

        val dockedX = if (dockedRight) maxX else minX
        val dockedY = (minY + (maxY - minY) * yFraction.coerceIn(0f, 1f)).coerceIn(minY, maxY)

        var dragging by remember { mutableStateOf(false) }
        var pressed by remember { mutableStateOf(false) }
        var dragX by remember { mutableFloatStateOf(dockedX) }
        var dragY by remember { mutableFloatStateOf(dockedY) }
        var wakeNonce by remember { mutableIntStateOf(0) }
        var idle by remember { mutableStateOf(false) }

        LaunchedEffect(wakeNonce, dragging, edgePeekEnabled) {
            if (dragging || !edgePeekEnabled) {
                idle = false
                return@LaunchedEffect
            }
            idle = false
            delay(IDLE_DELAY_MS)
            idle = true
        }

        val targetX = if (dragging) dragX else dockedX
        val targetY = if (dragging) dragY else dockedY
        val animXState = animateFloatAsState(
            targetValue = targetX,
            animationSpec = if (dragging) {
                tween(0)
            } else {
                spring(dampingRatio = 0.82f, stiffness = 480f)
            },
            label = "handle_x",
        )
        val animYState = animateFloatAsState(
            targetValue = targetY,
            animationSpec = if (dragging) {
                tween(0)
            } else {
                spring(dampingRatio = 0.85f, stiffness = 500f)
            },
            label = "handle_y",
        )
        val peekShiftState = animateFloatAsState(
            targetValue = if (idle && edgePeekEnabled && !dragging) {
                val edgeShift = sizePx * PEEK_HIDE_RATIO + edgeMarginPx
                if (dockedRight) edgeShift else -edgeShift
            } else {
                0f
            },
            animationSpec = tween(durationMillis = 280),
            label = "handle_peek",
        )
        val alphaAnimState = animateFloatAsState(
            targetValue = if (idle && edgePeekEnabled && !dragging) IDLE_ALPHA else 1f,
            animationSpec = tween(durationMillis = 260),
            label = "handle_alpha",
        )
        val scaleAnimState = animateFloatAsState(
            targetValue = if (pressed || dragging) 0.93f else 1f,
            animationSpec = spring(dampingRatio = 0.75f, stiffness = 850f),
            label = "handle_scale",
        )

        val latestMinX by rememberUpdatedState(minX)
        val latestMaxX by rememberUpdatedState(maxX)
        val latestMinY by rememberUpdatedState(minY)
        val latestMaxY by rememberUpdatedState(maxY)
        val latestParentW by rememberUpdatedState(parentWidthPx)
        val latestDockedX by rememberUpdatedState(dockedX)
        val latestDockedY by rememberUpdatedState(dockedY)
        val latestOnTap by rememberUpdatedState(onTap)
        val latestOnSettled by rememberUpdatedState(onPositionSettled)

        val cd = stringResource(R.string.display_controls_cd)

        Box(
            modifier = modifier
                .offset {
                    IntOffset(
                        (animXState.value + peekShiftState.value).roundToInt(),
                        animYState.value.roundToInt(),
                    )
                }
                .size(HANDLE_SIZE)
                .systemGestureExclusion()
                .graphicsLayer {
                    alpha = alphaAnimState.value
                    scaleX = scaleAnimState.value
                    scaleY = scaleAnimState.value
                    shadowElevation = if (idle) 3.dp.toPx() else 10.dp.toPx()
                    shape = CircleShape
                    clip = false
                }
                .background(tokens.card.copy(alpha = 0.92f), CircleShape)
                .border(
                    1.dp,
                    if (hasActiveIndicator) {
                        tokens.primary.copy(
                            alpha = 0.65f,
                        )
                    } else {
                        tokens.borderStrong
                    },
                    CircleShape,
                )
                .semantics {
                    contentDescription = cd
                    role = Role.Button
                }
                .pointerInput(sizePx, dragSlopPx) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        down.consume()
                        pressed = true
                        wakeNonce++
                        var moved = false
                        var totalDx = 0f
                        var totalDy = 0f
                        val startX = latestDockedX
                        val startY = latestDockedY
                        var curX = startX
                        var curY = startY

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
                                    dragging = true
                                }
                                if (moved) {
                                    change.consume()
                                    curX = (curX + delta.x).coerceIn(latestMinX, latestMaxX)
                                    curY = (curY + delta.y).coerceIn(latestMinY, latestMaxY)
                                    dragX = curX
                                    dragY = curY
                                }
                            }
                        } finally {
                            pressed = false
                            dragging = false
                        }
                        if (moved) {
                            val snapRight = (curX + sizePx / 2f) >= latestParentW / 2f
                            val spanY = (latestMaxY - latestMinY).coerceAtLeast(1f)
                            val nextFrac = ((curY - latestMinY) / spanY).coerceIn(0f, 1f)
                            latestOnSettled(snapRight, nextFrac)
                            wakeNonce++
                        } else {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            latestOnTap()
                            wakeNonce++
                        }
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = DisplayIcons.ControlHub,
                contentDescription = null,
                tint = if (hasActiveIndicator) tokens.primary else tokens.ink,
                modifier = Modifier.size(20.dp),
            )
            if (hasActiveIndicator) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .offset(x = (-4).dp, y = 4.dp)
                        .size(8.dp)
                        .background(tokens.success, CircleShape)
                        .border(1.5.dp, tokens.card, CircleShape),
                )
            }
        }
    }
}
