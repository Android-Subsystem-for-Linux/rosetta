package com.github.rosetta.app

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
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
import com.github.rosetta.displaysys.DisplayInputBridge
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
    private val PillShape = RoundedCornerShape(999.dp)

    @Composable
    fun Content(
        state: DisplayUiState,
        onResetZoom: () -> Unit,
        onReleaseDragLock: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val chargeProgress = remember { Animatable(0f) }
        var chargePos by remember { mutableStateOf<Offset?>(null) }
        val rippleProgress = remember { Animatable(1f) }
        var ripplePos by remember { mutableStateOf<Offset?>(null) }
        var rippleRightClick by remember { mutableStateOf(false) }

        LaunchedEffect(state.touchVisual?.id) {
            val ev = state.touchVisual ?: return@LaunchedEffect
            when (ev.kind) {
                DisplayInputBridge.TouchVisual.LONG_PRESS_START -> {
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

                DisplayInputBridge.TouchVisual.LONG_PRESS_CANCEL -> {
                    chargeProgress.snapTo(0f)
                    chargePos = null
                }

                DisplayInputBridge.TouchVisual.TAP -> {
                    chargeProgress.snapTo(0f)
                    chargePos = null
                    ripplePos = Offset(ev.x, ev.y)
                    rippleRightClick = false
                    rippleProgress.snapTo(0f)
                    rippleProgress.animateTo(1f, tween(durationMillis = RIPPLE_MS))
                    ripplePos = null
                }

                DisplayInputBridge.TouchVisual.RIGHT_CLICK -> {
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

        val topPad = with(density) { state.cutoutInsets.top.toDp() } + 10.dp
        val endPad = with(density) { state.cutoutInsets.right.toDp() } + 12.dp
        val bottomPad = with(density) { state.effectiveSafeInsets.bottom.toDp() } + 24.dp

        var lastToastText by remember { mutableStateOf("") }
        if (state.toast != null) {
            lastToastText = state.toast.text
        }

        Box(modifier = modifier.fillMaxSize()) {
            // Pure non-interactive Canvas for fingertip ripples & long-press right-click ring.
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

            // Compact top micro-HUD: Drag Lock banner + Zoom reset pill (only when active).
            val showMicroHud = state.activePanel == DisplayUiState.ActivePanel.NONE
            if (showMicroHud && (state.dragLocked || state.zoom > 1.02f)) {
                Row(
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .padding(top = topPad, start = 12.dp, end = endPad),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (state.dragLocked) {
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
                    if (state.zoom > 1.02f) {
                        val pct = String.format(Locale.US, "%.1f×", state.zoom)
                        Row(
                            modifier = Modifier
                                .clip(PillShape)
                                .background(tokens.card)
                                .border(1.dp, tokens.borderStrong, PillShape)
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
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }

            // Transient toast pill (mode switches, clipboard pasted, press-back-again exit).
            AnimatedVisibility(
                visible = state.toast != null,
                enter = fadeIn(tween(140)),
                exit = fadeOut(tween(220)),
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = bottomPad, start = 20.dp, end = 20.dp),
            ) {
                Box(
                    modifier = Modifier
                        .background(tokens.card, PillShape)
                        .border(1.dp, tokens.borderStrong, PillShape)
                        .padding(horizontal = 16.dp, vertical = 9.dp),
                ) {
                    Text(
                        text = state.toast?.text ?: lastToastText,
                        color = tokens.ink,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }
            }
        }
    }
}
