package com.github.asl.rosetta.dashboard.launch

import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Shader
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import com.github.asl.rosetta.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import kotlin.math.pow

/** Shared shimmer painter, placeholder shapes, and staggered reveal helpers for launch skeletons. */
internal object DashboardSkeletonPrimitives {
    private const val BAND_DELAY = 24f
    private const val BAND_RISE = 200f
    private const val RISE_EXPONENT = 3.2f
    const val SHIMMER_MS = 1_600
    private const val SHIMMER_ANGLE_DEG = 20f
    val CardCornerRadius = 16.dp
    val PanelCornerRadius = 20.dp
    val PillShape = RosettaTheme.Shapes.pill
    val TileShape = RosettaTheme.Shapes.xs
    val CardShape = RosettaTheme.Shapes.xl
    val PanelShape = RosettaTheme.Shapes.xxl

    private class OffsetHolder(var x: Float = 0f, var y: Float = 0f)

    class ShimmerPainter(val rootWidthPx: Float, inkArgb: Int) {
        private val bandWidthPx = (rootWidthPx * 0.6f).coerceAtLeast(1f)
        private val shader = LinearGradient(
            0f,
            0f,
            bandWidthPx,
            0f,
            intArrayOf(0, inkArgb, 0),
            floatArrayOf(0f, 0.5f, 1f),
            Shader.TileMode.CLAMP,
        )
        private val matrix = Matrix()
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            this.shader = this@ShimmerPainter.shader
        }

        fun drawRoundRect(
            canvas: android.graphics.Canvas,
            phase: Float,
            offsetX: Float,
            offsetY: Float,
            width: Float,
            height: Float,
            radiusPx: Float,
        ) {
            val tx = -bandWidthPx + (rootWidthPx + bandWidthPx * 2f) * phase
            matrix.setRotate(SHIMMER_ANGLE_DEG)
            matrix.postTranslate(tx - offsetX, -offsetY)
            shader.setLocalMatrix(matrix)
            canvas.drawRoundRect(0f, 0f, width, height, radiusPx, radiusPx, paint)
        }
    }

    /**
     * Card/panel container isolating the diagonal shimmer wave in its own lightweight RenderNode
     * drawn via a single rounded-rect shader call (no `clipRRect` stencil pass, no offscreen FBO,
     * and zero re-recording of static placeholder bars).
     */
    @Composable
    fun ShimmerSurface(
        shape: RoundedCornerShape,
        cornerRadius: Dp,
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        contentPadding: PaddingValues,
        fillContentHeight: Boolean,
        modifier: Modifier = Modifier,
        content: @Composable ColumnScope.() -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val offset = remember { OffsetHolder() }
        Box(
            modifier = modifier
                .onGloballyPositioned { coords ->
                    val pos = coords.positionInRoot()
                    offset.x = pos.x
                    offset.y = pos.y
                }
                .background(tokens.card, shape)
                .border(1.dp, tokens.border, shape),
        ) {
            val columnModifier = if (fillContentHeight) {
                Modifier.fillMaxSize().padding(contentPadding)
            } else {
                Modifier.padding(contentPadding)
            }
            Column(modifier = columnModifier, content = content)
            if (shimmerPhase != null) {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .graphicsLayer {}
                        .drawBehind {
                            if (size.width > 0f && size.height > 0f) {
                                val phase = shimmerPhase.value
                                val radiusPx = cornerRadius.toPx()
                                drawIntoCanvas { canvas ->
                                    shimmerPainter.drawRoundRect(
                                        canvas = canvas.nativeCanvas,
                                        phase = phase,
                                        offsetX = offset.x,
                                        offsetY = offset.y,
                                        width = size.width,
                                        height = size.height,
                                        radiusPx = radiusPx,
                                    )
                                }
                            }
                        },
                )
            }
        }
    }

    @Composable
    fun SkeletonTitle(
        sizeDp: Dp,
        heightDp: Dp,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val density = LocalDensity.current
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
                .height(heightDp)
                .onGloballyPositioned { onTitleTopChanged(it.positionInRoot().y) }
                .graphicsLayer { translationY = titleShiftPx() },
            contentAlignment = Alignment.CenterStart,
        ) {
            Text(
                text = stringResource(R.string.containers),
                color = tokens.ink,
                style = TextStyle(
                    fontFamily = RosettaTheme.SansFontFamily,
                    fontWeight = FontWeight.Bold,
                    fontSize = with(density) { sizeDp.toSp() },
                    letterSpacing = (-0.02).em,
                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                ),
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Clip,
            )
        }
    }

    @Composable
    fun PillBar(modifier: Modifier) {
        Box(modifier.background(RosettaTheme.tokens.skeletonBar, PillShape))
    }

    @Composable
    fun TileBox(modifier: Modifier) {
        Box(modifier.background(RosettaTheme.tokens.skeletonBar, TileShape))
    }

    fun Modifier.bandReveal(index: Int, revealedMs: () -> Float): Modifier = graphicsLayer {
        val ms = revealedMs()
        val shown = if (ms.isInfinite()) {
            1f
        } else {
            val t = ((ms - index * BAND_DELAY) / BAND_RISE).coerceIn(0f, 1f)
            1f - (1f - t).pow(RISE_EXPONENT)
        }
        alpha = shown
        translationY = (1f - shown) * 4.dp.toPx()
    }
}
