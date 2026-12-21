package com.github.asl.rosetta.display.controls

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.display.DisplayModifiers
import com.github.asl.rosetta.display.DisplayModifiers.clampedOverlayDrag
import com.github.asl.rosetta.display.EvdevKeys
import com.github.asl.rosetta.display.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import com.github.asl.rosetta.ui.theme.RosettaTheme.scaleOf
import kotlin.math.roundToInt

/**
 * Freely draggable floating virtual mouse pod with holdable Left/Middle/Right buttons,
 * Drag Lock toggle, and a tactile vertical scroll wheel strip usable one-handed or while zoomed.
 */
internal object DisplayVirtualMousePod {
    private val PodShape = RosettaTheme.Shapes.xxl
    private val ButtonShape = RosettaTheme.Shapes.lg
    private val WheelShape = RosettaTheme.Shapes.md
    private const val MARGIN_DP = 10f
    private const val SCROLL_DP_PER_NOTCH = 22f
    private const val GROOVE_STEP_DP = 7f

    @Composable
    fun Content(
        parentWidthPx: Int,
        parentHeightPx: Int,
        safeInsets: Insets,
        xFraction: Float,
        yFraction: Float,
        dragLocked: Boolean,
        naturalScroll: Boolean,
        onMouseButton: (evdevButton: Int, pressed: Boolean) -> Unit,
        onToggleDragLock: () -> Unit,
        onVirtualScroll: (deltaVHiRes: Int) -> Unit,
        onPositionChanged: (xFraction: Float, yFraction: Float) -> Unit,
        modifier: Modifier = Modifier,
    ) {
        if (parentWidthPx <= 0 || parentHeightPx <= 0) return
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val marginPx = MARGIN_DP * density.density

        var podW by remember { mutableIntStateOf(with(density) { 244.dp.roundToPx() }) }
        var podH by remember { mutableIntStateOf(with(density) { 56.dp.roundToPx() }) }

        val bounds = DisplayModifiers.OverlayBounds.compute(
            parentWidthPx = parentWidthPx,
            parentHeightPx = parentHeightPx,
            itemWidthPx = podW.toFloat(),
            itemHeightPx = podH.toFloat(),
            safeInsets = safeInsets,
            marginPx = marginPx,
        )
        val storedX = bounds.xAt(xFraction)
        val storedY = bounds.yAt(yFraction)

        val draggingState = remember { mutableStateOf(false) }
        val dragXState = remember { mutableFloatStateOf(storedX) }
        val dragYState = remember { mutableFloatStateOf(storedY) }

        val latestStoredX by rememberUpdatedState(storedX)
        val latestStoredY by rememberUpdatedState(storedY)
        val dragCallbacks = rememberUpdatedState(
            DisplayModifiers.OverlayDragCallbacks(
                bounds = bounds,
                startX = storedX,
                startY = storedY,
                onDraggingChanged = { draggingState.value = it },
                onDrag = { x, y ->
                    dragXState.floatValue = x
                    dragYState.floatValue = y
                },
                onDragEnd = { x, y ->
                    onPositionChanged(bounds.xFraction(x), bounds.yFraction(y))
                },
            ),
        )

        val dragCd = stringResource(R.string.display_mouse_drag_handle_cd)

        Row(
            modifier = modifier
                .offset {
                    val x = if (draggingState.value) dragXState.floatValue else latestStoredX
                    val y = if (draggingState.value) dragYState.floatValue else latestStoredY
                    IntOffset(x.roundToInt(), y.roundToInt())
                }
                .onSizeChanged {
                    podW = it.width
                    podH = it.height
                }
                .systemGestureExclusion()
                .elevatedSurface(
                    shape = PodShape,
                    backgroundColor = tokens.card,
                    borderColor = tokens.borderStrong,
                    topHighlightColor = tokens.topHighlight,
                    elevation = 10.dp,
                )
                .padding(horizontal = 6.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            // Drag grip
            Box(
                modifier = Modifier
                    .size(width = 24.dp, height = 44.dp)
                    .semantics { contentDescription = dragCd }
                    .clampedOverlayDrag(latest = dragCallbacks),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_display_drag_handle),
                    contentDescription = null,
                    tint = tokens.inkMuted,
                    modifier = Modifier.size(18.dp),
                )
            }

            HoldMouseButton(
                label = stringResource(R.string.display_mouse_left),
                contentDescription = stringResource(R.string.display_mouse_left_cd),
                evdevButton = EvdevKeys.BTN_LEFT,
                onMouseButton = onMouseButton,
            )

            // Drag Lock toggle
            val haptic = LocalHapticFeedback.current
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = ButtonShape,
                    backgroundColor = if (dragLocked) tokens.primary else tokens.surfaceSubtle,
                    modifier = Modifier.size(width = 36.dp, height = 44.dp),
                    borderColor = if (dragLocked) tokens.primary else tokens.border,
                    pressedScale = 0.94f,
                    selected = dragLocked,
                ) {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onToggleDragLock()
                },
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_display_drag_lock),
                    contentDescription = stringResource(R.string.display_action_drag_lock),
                    tint = if (dragLocked) tokens.onPrimary else tokens.ink,
                    modifier = Modifier.size(17.dp),
                )
            }

            // Vertical tactile scroll wheel strip
            ScrollWheelStrip(
                naturalScroll = naturalScroll,
                onScroll = onVirtualScroll,
            )

            HoldMouseButton(
                label = stringResource(R.string.display_mouse_middle),
                contentDescription = stringResource(R.string.display_mouse_middle_cd),
                evdevButton = EvdevKeys.BTN_MIDDLE,
                onMouseButton = onMouseButton,
                minWidthDp = 34,
            )

            HoldMouseButton(
                label = stringResource(R.string.display_mouse_right),
                contentDescription = stringResource(R.string.display_mouse_right_cd),
                evdevButton = EvdevKeys.BTN_RIGHT,
                onMouseButton = onMouseButton,
            )
        }
    }

    @Composable
    private fun HoldMouseButton(
        label: String,
        contentDescription: String,
        evdevButton: Int,
        onMouseButton: (Int, Boolean) -> Unit,
        minWidthDp: Int = 44,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        var pressed by remember { mutableStateOf(false) }
        val latestCallback by rememberUpdatedState(onMouseButton)
        val scale = animateFloatAsState(
            targetValue = if (pressed) 0.94f else 1f,
            animationSpec = spring(dampingRatio = 0.72f, stiffness = 900f),
            label = "mouse_button_scale",
        )

        Box(
            modifier = Modifier
                .scaleOf(scale)
                .defaultMinSize(minWidth = minWidthDp.dp, minHeight = 44.dp)
                .clip(ButtonShape)
                .background(if (pressed) tokens.primary else tokens.surfaceSubtle)
                .border(1.dp, if (pressed) tokens.primary else tokens.border, ButtonShape)
                .semantics(mergeDescendants = true) {
                    this.contentDescription = contentDescription
                    this.role = Role.Button
                    onClick(label = contentDescription) {
                        latestCallback(evdevButton, true)
                        latestCallback(evdevButton, false)
                        true
                    }
                }
                .pointerInput(evdevButton) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        down.consume()
                        pressed = true
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        latestCallback(evdevButton, true)
                        try {
                            waitForUpOrCancellation()?.consume()
                        } finally {
                            pressed = false
                            latestCallback(evdevButton, false)
                        }
                    }
                }
                .padding(horizontal = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (pressed) tokens.onPrimary else tokens.ink,
                fontSize = 13.sp,
                fontWeight = FontWeight.Bold,
            )
        }
    }

    @Composable
    private fun ScrollWheelStrip(naturalScroll: Boolean, onScroll: (Int) -> Unit) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        var active by remember { mutableStateOf(false) }
        var tickPhase by remember { mutableFloatStateOf(0f) }
        val latestNatural by rememberUpdatedState(naturalScroll)
        val latestOnScroll by rememberUpdatedState(onScroll)
        val hiResPerPx = EvdevKeys.WHEEL_HI_RES_STEP /
            (SCROLL_DP_PER_NOTCH * density.density.coerceAtLeast(1f))
        val grooveStepPx = with(density) { GROOVE_STEP_DP.dp.toPx() }.coerceAtLeast(1f)
        val cd = stringResource(R.string.display_mouse_scroll_cd)

        Box(
            modifier = Modifier
                .width(34.dp)
                .height(44.dp)
                .clip(WheelShape)
                .background(
                    if (active) tokens.primary.copy(alpha = 0.22f) else tokens.surfaceSubtle,
                )
                .border(
                    1.dp,
                    if (active) tokens.primary else tokens.border,
                    WheelShape,
                )
                .semantics { contentDescription = cd }
                .pointerInput(hiResPerPx, grooveStepPx) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        down.consume()
                        active = true
                        var accum = 0f
                        try {
                            while (true) {
                                val ev = awaitPointerEvent()
                                val ch = ev.changes.firstOrNull { it.id == down.id } ?: break
                                if (!ch.pressed) {
                                    ch.consume()
                                    break
                                }
                                val dy = ch.position.y - ch.previousPosition.y
                                ch.consume()
                                if (dy != 0f) {
                                    val nextPhase = tickPhase + dy * 0.45f
                                    tickPhase = ((nextPhase % grooveStepPx) + grooveStepPx) %
                                        grooveStepPx
                                    val dir = if (latestNatural) 1f else -1f
                                    accum += dy * dir * hiResPerPx
                                    val step = accum.toInt()
                                    if (step != 0) {
                                        accum -= step
                                        latestOnScroll(step)
                                    }
                                }
                            }
                        } finally {
                            active = false
                        }
                    }
                },
        ) {
            Canvas(Modifier.matchParentSize()) {
                val grooveColor = if (active) {
                    tokens.primary
                } else {
                    tokens.inkMuted.copy(
                        alpha = 0.55f,
                    )
                }
                val stepY = grooveStepPx
                val offset = ((tickPhase % stepY) + stepY) % stepY
                val insetX = 8.dp.toPx()
                var y = offset
                while (y < size.height - 4.dp.toPx()) {
                    if (y > 4.dp.toPx()) {
                        drawLine(
                            color = grooveColor,
                            start = Offset(insetX, y),
                            end = Offset(size.width - insetX, y),
                            strokeWidth = 1.8.dp.toPx(),
                            cap = StrokeCap.Round,
                        )
                    }
                    y += stepY
                }
            }
        }
    }
}
