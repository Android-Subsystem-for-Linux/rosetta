package com.github.asl.rosetta.graphics.controls

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.graphics.DisplayModifiers
import com.github.asl.rosetta.graphics.DisplayModifiers.clampedOverlayDrag
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import kotlin.math.roundToInt
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.delay

/**
 * 2D draggable, edge-snapping floating handle with idle edge-peek semi-hiding, inspired by
 * mobile remote-desktop clients (ToDesk / Sunlogin / RustDesk).
 */
internal object DisplayFloatingHandle {
    private val HANDLE_SIZE = 44.dp
    private val EDGE_MARGIN = 10.dp
    private const val DRAG_SLOP_DP = 7f
    private val IDLE_DELAY = 2_500.milliseconds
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

        val bounds = DisplayModifiers.OverlayBounds.compute(
            parentWidthPx = parentWidthPx,
            parentHeightPx = parentHeightPx,
            itemWidthPx = sizePx,
            itemHeightPx = sizePx,
            safeInsets = safeInsets,
            marginPx = edgeMarginPx,
        )
        val dockedX = if (dockedRight) bounds.maxX else bounds.minX
        val dockedY = bounds.yAt(yFraction)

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
            delay(IDLE_DELAY)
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

        val dragCallbacks = rememberUpdatedState(
            DisplayModifiers.OverlayDragCallbacks(
                bounds = bounds,
                startX = dockedX,
                startY = dockedY,
                onPressChanged = { isPressed ->
                    pressed = isPressed
                    if (isPressed) wakeNonce++
                },
                onDraggingChanged = { dragging = it },
                onDrag = { x, y ->
                    dragX = x
                    dragY = y
                },
                onDragEnd = { x, y ->
                    val snapRight = (x + sizePx / 2f) >= parentWidthPx / 2f
                    onPositionSettled(snapRight, bounds.yFraction(y))
                    wakeNonce++
                },
                onTap = {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onTap()
                    wakeNonce++
                },
            ),
        )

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
                .clampedOverlayDrag(latest = dragCallbacks, dragSlopPx = dragSlopPx),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                painter = painterResource(R.drawable.ic_display_control_hub),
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
