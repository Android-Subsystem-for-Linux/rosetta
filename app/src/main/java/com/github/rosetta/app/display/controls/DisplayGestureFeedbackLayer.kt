package com.github.rosetta.app.display.controls

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.rosetta.app.R
import com.github.rosetta.app.display.DisplayUiState
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.app.ui.theme.RosettaTheme.elevatedSurface
import com.github.rosetta.sys.display.activity.TouchVisual
import java.util.Locale
import kotlinx.coroutines.delay

/**
 * Non-intercepting visual feedback layer over the Wayland SurfaceView:
 * - Long-press right-click circular charge arc around the fingertip
 * - Subtle tap & right-click ripples
 * - Compact top-safe zoom reset pill & active drag-lock release banner
 * - Transient status / back-exit toast pill
 */
internal object DisplayGestureFeedbackLayer {
    private const val LONG_PRESS_REVEAL_DELAY_MS = 130L
    private const val LONG_PRESS_CHARGE_MS = 290
    private const val RIPPLE_MS = 260
    private val PillShape = RosettaTheme.Shapes.pill

    @Composable
    fun Content(
        activePanel: DisplayUiState.ActivePanel,
        dragLocked: Boolean,
        oneShotRightClick: Boolean,
        toast: DisplayUiState.ToastMessage?,
        cutoutInsets: Insets,
        safeInsets: Insets,
        zoomState: FloatState,
        touchVisualState: State<DisplayUiState.TouchVisualEvent?>,
        onResetZoom: () -> Unit,
        onReleaseDragLock: () -> Unit,
        onCancelOneShotRightClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val topPad = with(density) { cutoutInsets.top.toDp() } + 10.dp
        val leftPad = with(density) { cutoutInsets.left.toDp() } + 12.dp
        val rightPad = with(density) { cutoutInsets.right.toDp() } + 12.dp
        val bottomPad = with(density) { safeInsets.bottom.toDp() } + 24.dp

        var lastToastText by remember { mutableStateOf("") }
        if (toast != null) {
            lastToastText = toast.text
        }

        Box(modifier = modifier.fillMaxSize()) {
            TouchRippleCanvas(touchVisualState)

            if (activePanel == DisplayUiState.ActivePanel.NONE) {
                MicroHud(
                    dragLocked = dragLocked,
                    oneShotRightClick = oneShotRightClick,
                    zoomState = zoomState,
                    onResetZoom = onResetZoom,
                    onReleaseDragLock = onReleaseDragLock,
                    onCancelOneShotRightClick = onCancelOneShotRightClick,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .absolutePadding(left = leftPad, top = topPad, right = rightPad),
                )
            }

            AnimatedVisibility(
                visible = toast != null,
                enter = fadeIn(tween(140)),
                exit = fadeOut(tween(220)),
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = bottomPad, start = 20.dp, end = 20.dp),
            ) {
                Box(
                    modifier = Modifier
                        .elevatedSurface(
                            shape = PillShape,
                            backgroundColor = tokens.card,
                            borderColor = tokens.borderStrong,
                            topHighlightColor = tokens.topHighlight,
                            elevation = 8.dp,
                        )
                        .padding(horizontal = 16.dp, vertical = 9.dp),
                ) {
                    Text(
                        text = toast?.text ?: lastToastText,
                        color = tokens.ink,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }
            }
        }
    }

    @Composable
    private fun TouchRippleCanvas(touchVisualState: State<DisplayUiState.TouchVisualEvent?>) {
        val tokens = RosettaTheme.tokens
        val chargeProgress = remember { Animatable(0f) }
        var chargePos by remember { mutableStateOf<Offset?>(null) }
        val rippleProgress = remember { Animatable(1f) }
        var ripplePos by remember { mutableStateOf<Offset?>(null) }
        var rippleRightClick by remember { mutableStateOf(false) }

        val event = touchVisualState.value
        LaunchedEffect(event?.id) {
            val ev = event ?: return@LaunchedEffect
            when (ev.kind) {
                TouchVisual.LONG_PRESS_START -> {
                    chargePos = Offset(ev.x, ev.y)
                    chargeProgress.snapTo(0f)
                    delay(LONG_PRESS_REVEAL_DELAY_MS)
                    chargeProgress.animateTo(
                        targetValue = 1f,
                        animationSpec = tween(
                            durationMillis = LONG_PRESS_CHARGE_MS,
                            easing = LinearEasing,
                        ),
                    )
                }

                TouchVisual.LONG_PRESS_CANCEL -> {
                    chargeProgress.snapTo(0f)
                    chargePos = null
                }

                TouchVisual.TAP -> {
                    chargeProgress.snapTo(0f)
                    chargePos = null
                    ripplePos = Offset(ev.x, ev.y)
                    rippleRightClick = false
                    rippleProgress.snapTo(0f)
                    rippleProgress.animateTo(1f, tween(durationMillis = RIPPLE_MS))
                    ripplePos = null
                }

                TouchVisual.RIGHT_CLICK -> {
                    chargeProgress.snapTo(0f)
                    chargePos = null
                    ripplePos = Offset(ev.x, ev.y)
                    rippleRightClick = true
                    rippleProgress.snapTo(0f)
                    rippleProgress.animateTo(1f, tween(durationMillis = RIPPLE_MS + 60))
                    ripplePos = null
                }
            }
        }

        Canvas(Modifier.fillMaxSize()) {
            val cPos = chargePos
            val cProg = chargeProgress.value
            if (cPos != null && cProg > 0.01f) {
                val radius = 26.dp.toPx()
                val stroke = 3.dp.toPx()
                drawCircle(
                    color = tokens.ink.copy(alpha = 0.22f),
                    radius = radius,
                    center = cPos,
                    style = Stroke(width = stroke),
                )
                drawArc(
                    color = tokens.primary,
                    startAngle = -90f,
                    sweepAngle = 360f * cProg,
                    useCenter = false,
                    topLeft = Offset(cPos.x - radius, cPos.y - radius),
                    size = Size(radius * 2f, radius * 2f),
                    style = Stroke(width = stroke, cap = StrokeCap.Round),
                )
            }

            val rPos = ripplePos
            val rProg = rippleProgress.value
            if (rPos != null && rProg < 1f) {
                val fade = (1f - rProg).coerceIn(0f, 1f)
                val baseR = (if (rippleRightClick) 14.dp else 8.dp).toPx()
                val expandR = (if (rippleRightClick) 26.dp else 18.dp).toPx()
                val color = if (rippleRightClick) tokens.primary else tokens.ink
                drawCircle(
                    color = color.copy(alpha = fade * if (rippleRightClick) 0.85f else 0.45f),
                    radius = baseR + expandR * rProg,
                    center = rPos,
                    style = Stroke(width = (if (rippleRightClick) 2.5.dp else 1.8.dp).toPx()),
                )
                if (rippleRightClick) {
                    drawCircle(
                        color = tokens.primary.copy(alpha = fade * 0.22f),
                        radius = (baseR + expandR * rProg) * 0.65f,
                        center = rPos,
                    )
                }
            }
        }
    }

    @Composable
    private fun MicroHud(
        dragLocked: Boolean,
        oneShotRightClick: Boolean,
        zoomState: FloatState,
        onResetZoom: () -> Unit,
        onReleaseDragLock: () -> Unit,
        onCancelOneShotRightClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val zoom = zoomState.floatValue
        if (!dragLocked && !oneShotRightClick && zoom <= 1.02f) return
        FlowRow(
            modifier = modifier,
            horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (oneShotRightClick) {
                Row(
                    modifier = Modifier
                        .clip(PillShape)
                        .background(tokens.primary)
                        .clickable(onClick = onCancelOneShotRightClick)
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = DisplayIcons.TouchPointer,
                        contentDescription = null,
                        tint = tokens.onPrimary,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        text = stringResource(R.string.display_one_shot_right_banner),
                        color = tokens.onPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
            if (dragLocked) {
                Row(
                    modifier = Modifier
                        .clip(PillShape)
                        .background(tokens.primary)
                        .clickable(onClick = onReleaseDragLock)
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = DisplayIcons.DragLock,
                        contentDescription = null,
                        tint = tokens.onPrimary,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        text = stringResource(R.string.display_drag_lock_banner),
                        color = tokens.onPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
            if (zoom > 1.02f) {
                val pct = String.format(Locale.US, "%.1f×", zoom)
                Row(
                    modifier = Modifier
                        .elevatedSurface(
                            shape = PillShape,
                            backgroundColor = tokens.card,
                            borderColor = tokens.borderStrong,
                            topHighlightColor = tokens.topHighlight,
                            elevation = 6.dp,
                        )
                        .clip(PillShape)
                        .clickable(onClick = onResetZoom)
                        .padding(horizontal = 11.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = DisplayIcons.ZoomReset,
                        contentDescription = null,
                        tint = tokens.primary,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(Modifier.width(5.dp))
                    Text(
                        text = stringResource(R.string.display_zoom_badge, pct),
                        color = tokens.ink,
                        fontFamily = RosettaTheme.MonoFontFamily,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }
}
