package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.client.StylusIndicator
import com.github.asl.sys.graphics.client.StylusTool
import com.github.asl.sys.graphics.client.TabletActiveArea
import com.github.asl.sys.graphics.client.TabletMode
import kotlin.math.roundToInt

/**
 * Non-intercepting graphics-tablet wireframe and live stylus hover/touch halo over the pure-black
 * OLED companion surface. Automatically dims strokes and hides text badges when OLED dim is active
 * to prevent burn-in.
 */
internal object DisplayTabletOverlay {
    private const val MIN_AREA_PX = 8f

    @Composable
    fun Content(
        tabletMode: TabletMode,
        activeArea: TabletActiveArea,
        stylusIndicatorState: State<StylusIndicator>,
        oledDimActive: Boolean,
        minLeftPx: Int,
        minTopPx: Int,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val areaWidth = activeArea.rightPx - activeArea.leftPx
        val areaHeight = activeArea.bottomPx - activeArea.topPx
        val showArea = tabletMode != TabletMode.OFF &&
            activeArea.active &&
            areaWidth >= MIN_AREA_PX &&
            areaHeight >= MIN_AREA_PX
        val inProximity by remember(stylusIndicatorState) {
            derivedStateOf { stylusIndicatorState.value.inProximity }
        }
        val stylusTool by remember(stylusIndicatorState) {
            derivedStateOf { stylusIndicatorState.value.tool }
        }

        if (!showArea && !inProximity) return

        Box(modifier = modifier.fillMaxSize()) {
            Canvas(Modifier.fillMaxSize()) {
                if (showArea) {
                    drawActiveAreaWireframe(
                        area = activeArea,
                        accent = tokens.primary,
                        dimmed = oledDimActive,
                    )
                }
                val indicator = stylusIndicatorState.value
                if (indicator.inProximity) {
                    drawStylusHalo(
                        indicator = indicator,
                        penColor = tokens.primary,
                        eraserColor = tokens.warning,
                        dimmed = oledDimActive,
                    )
                }
            }

            if (showArea && !oledDimActive) {
                TabletBadge(
                    tabletMode = tabletMode,
                    activeArea = activeArea,
                    stylusTool = stylusTool,
                    minLeftPx = minLeftPx,
                    minTopPx = minTopPx,
                )
            }
        }
    }

    @Composable
    private fun TabletBadge(
        tabletMode: TabletMode,
        activeArea: TabletActiveArea,
        stylusTool: StylusTool,
        minLeftPx: Int,
        minTopPx: Int,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val insetPx = with(density) { 12.dp.roundToPx() }
        val modeLabel = stringResource(DisplayUiState.tabletModeLabelRes(tabletMode))
        val scalePct = (activeArea.areaScale * 100f).roundToInt().coerceIn(50, 100)
        val toolLabel = stringResource(
            when (stylusTool) {
                StylusTool.PEN -> R.string.display_tablet_tool_pen
                StylusTool.ERASER -> R.string.display_tablet_tool_eraser
            },
        )
        val badgeText = stringResource(
            R.string.display_tablet_badge_format,
            modeLabel,
            scalePct,
            toolLabel,
        )

        Row(
            modifier = Modifier
                .absoluteOffset {
                    IntOffset(
                        x = maxOf(activeArea.leftPx.roundToInt() + insetPx, minLeftPx),
                        y = maxOf(activeArea.topPx.roundToInt() + insetPx, minTopPx),
                    )
                }
                .background(tokens.glassDarkSurface.copy(alpha = 0.72f), RosettaTheme.Shapes.pill)
                .border(1.dp, tokens.glassDarkBorder, RosettaTheme.Shapes.pill)
                .padding(horizontal = 9.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = badgeText,
                color = tokens.glassDarkMuted,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Medium,
            )
            if (activeArea.forceProportions) {
                Text(
                    text = stringResource(R.string.display_tablet_ratio_badge),
                    color = tokens.primary,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            if (activeArea.leftHanded) {
                Text(
                    text = stringResource(R.string.display_tablet_left_badge),
                    color = tokens.warning,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }

    private fun DrawScope.drawActiveAreaWireframe(
        area: TabletActiveArea,
        accent: Color,
        dimmed: Boolean,
    ) {
        val left = area.leftPx
        val top = area.topPx
        val width = area.rightPx - left
        val height = area.bottomPx - top
        val cornerPx = 14.dp.toPx()
        val frameAlpha = if (dimmed) 0.08f else 0.22f
        val bracketAlpha = if (dimmed) 0.22f else 0.68f

        drawRoundRect(
            color = Color.White.copy(alpha = frameAlpha),
            topLeft = Offset(left, top),
            size = Size(width, height),
            cornerRadius = CornerRadius(cornerPx, cornerPx),
            style = Stroke(width = 1.dp.toPx()),
        )

        val arm = 18.dp.toPx().coerceAtMost(minOf(width, height) * 0.25f)
        val stroke = 2.2.dp.toPx()
        val bracketColor = accent.copy(alpha = bracketAlpha)
        val right = area.rightPx
        val bottom = area.bottomPx

        drawCornerBracket(left, top, arm, arm, bracketColor, stroke)
        drawCornerBracket(right, top, -arm, arm, bracketColor, stroke)
        drawCornerBracket(left, bottom, arm, -arm, bracketColor, stroke)
        drawCornerBracket(right, bottom, -arm, -arm, bracketColor, stroke)
    }

    private fun DrawScope.drawCornerBracket(
        x: Float,
        y: Float,
        dx: Float,
        dy: Float,
        color: Color,
        strokeWidth: Float,
    ) {
        drawLine(
            color = color,
            start = Offset(x, y),
            end = Offset(x + dx, y),
            strokeWidth = strokeWidth,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = color,
            start = Offset(x, y),
            end = Offset(x, y + dy),
            strokeWidth = strokeWidth,
            cap = StrokeCap.Round,
        )
    }

    private fun DrawScope.drawStylusHalo(
        indicator: StylusIndicator,
        penColor: Color,
        eraserColor: Color,
        dimmed: Boolean,
    ) {
        val center = Offset(indicator.xPx, indicator.yPx)
        val baseColor = when (indicator.tool) {
            StylusTool.PEN -> penColor
            StylusTool.ERASER -> eraserColor
        }
        val ringAlpha = when {
            dimmed -> 0.30f
            indicator.touching -> 0.85f
            else -> 0.65f
        }
        val fillAlpha = if (dimmed) 0.06f else 0.16f
        val radius = if (indicator.touching) {
            (10.dp + 14.dp * indicator.pressure.coerceIn(0f, 1f)).toPx()
        } else {
            12.dp.toPx()
        }

        if (indicator.touching) {
            drawCircle(
                color = baseColor.copy(alpha = fillAlpha),
                radius = radius,
                center = center,
            )
        }
        drawCircle(
            color = baseColor.copy(alpha = ringAlpha),
            radius = radius,
            center = center,
            style = Stroke(width = if (indicator.touching) 2.dp.toPx() else 1.5.dp.toPx()),
        )
        drawCircle(
            color = baseColor.copy(alpha = ringAlpha),
            radius = 2.dp.toPx(),
            center = center,
        )
    }
}
