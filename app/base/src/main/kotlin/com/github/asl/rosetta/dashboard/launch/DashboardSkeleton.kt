package com.github.asl.rosetta.dashboard.launch

import android.animation.ValueAnimator
import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.Shader
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.core.graphics.Insets
import com.github.asl.rosetta.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import kotlin.math.pow

/**
 * The containers page before it exists, laid out like the web UI's compact or expanded shell so
 * the launch screen can hand over to the real page in place.
 */
internal object DashboardSkeleton {
    private const val BAND_DELAY = 24f
    private const val BAND_RISE = 200f
    private const val RISE_EXPONENT = 3.2f
    private const val SHIMMER_MS = 1_600
    private const val SHIMMER_ANGLE_DEG = 20f
    private val CardCornerRadius = 16.dp
    private val PanelCornerRadius = 20.dp
    private val PillShape = RosettaTheme.Shapes.pill
    private val TileShape = RosettaTheme.Shapes.xs
    private val CardShape = RosettaTheme.Shapes.xl
    private val PanelShape = RosettaTheme.Shapes.xxl

    private class OffsetHolder(var x: Float = 0f, var y: Float = 0f)

    private class ShimmerPainter(val rootWidthPx: Float, inkArgb: Int) {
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

    @Composable
    fun Content(
        windowWidthPx: Int,
        insets: Insets,
        hinge: Rect?,
        shimmering: Boolean,
        revealedMs: () -> Float,
        dim: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val fallbackWidthPx = LocalWindowInfo.current.containerSize.width
        val effectiveWidthPx = if (windowWidthPx > 0) windowWidthPx else fallbackWidthPx
        val widthDp = effectiveWidthPx / density.density.coerceAtLeast(1f)
        val expanded = widthDp >= 600f
        val wideSidebar = widthDp >= 840f

        val runShimmer = shimmering && ValueAnimator.areAnimatorsEnabled()
        val shimmerPhase: State<Float>? = if (runShimmer) {
            val transition = rememberInfiniteTransition(label = "skeleton_shimmer")
            transition.animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(durationMillis = SHIMMER_MS, easing = LinearEasing),
                    repeatMode = RepeatMode.Restart,
                ),
                label = "shimmer_phase",
            )
        } else {
            null
        }
        val shimmerInkArgb = tokens.skeletonBar.toArgb()
        val shimmerPainter = remember(effectiveWidthPx, shimmerInkArgb) {
            ShimmerPainter(effectiveWidthPx.toFloat(), shimmerInkArgb)
        }

        val padLeft = with(density) { insets.left.toDp() }
        val padTop = with(density) { insets.top.toDp() }
        val padRight = with(density) { insets.right.toDp() }
        val padBottom = with(density) { insets.bottom.toDp() }

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.page)
                .clearAndSetSemantics {},
        ) {
            val contentModifier = Modifier
                .fillMaxSize()
                .drawWithContent {
                    if (hinge != null) {
                        clipRect(
                            left = hinge.left.toFloat(),
                            top = hinge.top.toFloat(),
                            right = hinge.right.toFloat(),
                            bottom = hinge.bottom.toFloat(),
                            clipOp = ClipOp.Difference,
                        ) { this@drawWithContent.drawContent() }
                    } else {
                        drawContent()
                    }
                }
                .graphicsLayer { alpha = dim() }
                .absolutePadding(left = padLeft, top = padTop, right = padRight, bottom = padBottom)

            if (expanded) {
                ExpandedSkeleton(
                    wideSidebar = wideSidebar,
                    revealedMs = revealedMs,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
                    shimmerPainter = shimmerPainter,
                    shimmerPhase = shimmerPhase,
                    modifier = contentModifier,
                )
            } else {
                CompactSkeleton(
                    revealedMs = revealedMs,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
                    shimmerPainter = shimmerPainter,
                    shimmerPhase = shimmerPhase,
                    modifier = contentModifier,
                )
            }
        }
    }

    @Composable
    private fun CompactSkeleton(
        revealedMs: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        modifier: Modifier = Modifier,
    ) {
        Column(
            modifier = modifier.padding(start = 12.dp, top = 44.dp, end = 12.dp),
        ) {
            CompactHeaderBands(revealedMs, titleShiftPx, onTitleTopChanged)

            CompactContainerCard(
                shimmerPainter = shimmerPainter,
                shimmerPhase = shimmerPhase,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 27.dp, end = 7.dp)
                    .bandReveal(5, revealedMs),
            )
            CompactContainerCard(
                shimmerPainter = shimmerPainter,
                shimmerPhase = shimmerPhase,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 12.dp, end = 7.dp)
                    .bandReveal(6, revealedMs),
            )
            CompactContainerCard(
                shimmerPainter = shimmerPainter,
                shimmerPhase = shimmerPhase,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 12.dp, end = 7.dp)
                    .bandReveal(7, revealedMs),
            )
        }
    }

    @Composable
    private fun CompactHeaderBands(
        revealedMs: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
    ) {
        // Title with "Create container" and the overflow button.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .bandReveal(0, revealedMs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            SkeletonTitle(
                sizeDp = 24.dp,
                heightDp = 32.dp,
                titleShiftPx = titleShiftPx,
                onTitleTopChanged = onTitleTopChanged,
                modifier = Modifier.weight(1f),
            )
            Spacer(Modifier.width(8.dp))
            PillBar(Modifier.weight(0.95f).widthIn(max = 150.dp).height(33.dp))
            Spacer(Modifier.width(8.dp))
            PillBar(Modifier.size(33.dp, 33.dp))
        }

        // Subtitle.
        PillBar(
            Modifier
                .padding(top = 8.dp)
                .fillMaxWidth(0.58f)
                .widthIn(max = 200.dp)
                .height(12.dp)
                .bandReveal(1, revealedMs),
        )

        // Total, running and stopped counts.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 9.dp)
                .height(14.dp)
                .bandReveal(2, revealedMs),
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Spacer(Modifier.width(3.dp))
            PillBar(Modifier.width(52.dp).fillMaxHeight())
            PillBar(Modifier.width(68.dp).fillMaxHeight())
            PillBar(Modifier.width(68.dp).fillMaxHeight())
        }

        // Search + filter, sort and view buttons.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 29.dp)
                .height(33.dp)
                .bandReveal(3, revealedMs),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            PillBar(Modifier.weight(1.4f).fillMaxHeight())
            PillBar(Modifier.width(33.dp).fillMaxHeight())
            PillBar(Modifier.weight(1f).widthIn(max = 89.dp).fillMaxHeight())
            PillBar(Modifier.weight(0.85f).widthIn(max = 75.dp).fillMaxHeight())
        }

        // Page range.
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.End,
        ) {
            PillBar(
                Modifier
                    .padding(top = 10.dp, end = 3.dp)
                    .size(41.dp, 10.dp)
                    .bandReveal(4, revealedMs),
            )
        }
    }

    @Composable
    private fun CompactContainerCard(
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        ShimmerSurface(
            shape = CardShape,
            cornerRadius = CardCornerRadius,
            shimmerPainter = shimmerPainter,
            shimmerPhase = shimmerPhase,
            contentPadding = PaddingValues(start = 13.dp, top = 8.dp, end = 13.dp, bottom = 13.dp),
            fillContentHeight = false,
            modifier = modifier,
        ) {
            Row(
                modifier = Modifier.fillMaxWidth().height(30.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TileBox(Modifier.size(15.dp))
                Spacer(Modifier.width(12.dp))
                PillBar(Modifier.size(29.dp))
                Spacer(Modifier.width(11.dp))
                PillBar(Modifier.size(59.dp, 12.dp))
            }
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 7.dp).height(24.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                PillBar(Modifier.size(65.dp, 12.dp))
                Spacer(Modifier.weight(1f))
                PillBar(Modifier.width(75.dp).fillMaxHeight())
            }
            Box(
                Modifier
                    .fillMaxWidth()
                    .padding(top = 8.dp)
                    .height(1.dp)
                    .background(tokens.border),
            )
            PillBar(Modifier.padding(top = 12.dp).size(52.dp, 12.dp))
            PillBar(
                Modifier
                    .padding(top = 13.dp)
                    .fillMaxWidth(0.55f)
                    .widthIn(max = 167.dp)
                    .height(12.dp),
            )
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 11.dp).height(24.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                PillBar(Modifier.size(41.dp, 12.dp))
                Spacer(Modifier.weight(1f))
                PillBar(Modifier.widthIn(max = 123.dp).fillMaxWidth(0.45f).fillMaxHeight())
            }
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
            ) {
                PillBar(Modifier.size(53.dp, 12.dp))
                Spacer(Modifier.weight(1f))
                PillBar(Modifier.size(80.dp, 12.dp))
            }
        }
    }

    @Composable
    private fun ExpandedSkeleton(
        wideSidebar: Boolean,
        revealedMs: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        modifier: Modifier = Modifier,
    ) {
        val sidebarWidth = if (wideSidebar) 288.dp else 64.dp
        Box(modifier = modifier) {
            Row(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(bottom = 32.dp),
            ) {
                ExpandedSidebar(
                    sidebarWidth = sidebarWidth,
                    wideSidebar = wideSidebar,
                    revealedMs = revealedMs,
                )
                ExpandedMainPanel(
                    revealedMs = revealedMs,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
                    shimmerPainter = shimmerPainter,
                    shimmerPhase = shimmerPhase,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .padding(top = 8.dp, bottom = 8.dp, end = 8.dp),
                )
            }

            // Engine status bar.
            Row(
                modifier = Modifier
                    .align(Alignment.BottomStart)
                    .fillMaxWidth()
                    .height(32.dp)
                    .padding(horizontal = 16.dp)
                    .bandReveal(13, revealedMs),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                PillBar(Modifier.size(92.dp, 12.dp))
                Spacer(Modifier.width(16.dp))
                PillBar(Modifier.size(64.dp, 12.dp))
                Spacer(Modifier.width(16.dp))
                PillBar(Modifier.size(120.dp, 12.dp))
            }
        }
    }

    @Composable
    private fun ExpandedSidebar(sidebarWidth: Dp, wideSidebar: Boolean, revealedMs: () -> Float) {
        Column(
            modifier = Modifier
                .width(sidebarWidth)
                .fillMaxHeight()
                .padding(start = 16.dp, top = 20.dp, end = 16.dp)
                .bandReveal(0, revealedMs),
        ) {
            TileBox(Modifier.size(32.dp))
            repeat(6) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 8.dp)
                        .height(40.dp)
                        .padding(start = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    TileBox(Modifier.size(20.dp))
                    if (wideSidebar) {
                        Spacer(Modifier.width(14.dp))
                        PillBar(Modifier.size(120.dp, 12.dp))
                    }
                }
            }
        }
    }

    @Composable
    private fun ExpandedMainPanel(
        revealedMs: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        ShimmerSurface(
            shape = PanelShape,
            cornerRadius = PanelCornerRadius,
            shimmerPainter = shimmerPainter,
            shimmerPhase = shimmerPhase,
            contentPadding = PaddingValues(20.dp),
            fillContentHeight = true,
            modifier = modifier,
        ) {
            Row(
                modifier = Modifier.fillMaxWidth().bandReveal(1, revealedMs),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                SkeletonTitle(
                    sizeDp = 30.dp,
                    heightDp = 36.dp,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
                    modifier = Modifier.weight(1f),
                )
                PillBar(Modifier.size(150.dp, 36.dp))
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.size(36.dp))
            }
            PillBar(
                Modifier
                    .padding(top = 8.dp)
                    .size(200.dp, 12.dp)
                    .bandReveal(2, revealedMs),
            )
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 14.dp)
                    .height(14.dp)
                    .bandReveal(3, revealedMs),
            ) {
                PillBar(Modifier.width(55.dp).fillMaxHeight())
                Spacer(Modifier.width(24.dp))
                PillBar(Modifier.width(73.dp).fillMaxHeight())
                Spacer(Modifier.width(24.dp))
                PillBar(Modifier.width(74.dp).fillMaxHeight())
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 28.dp)
                    .height(36.dp)
                    .bandReveal(4, revealedMs),
            ) {
                PillBar(Modifier.width(240.dp).fillMaxHeight())
                Spacer(Modifier.weight(1f))
                PillBar(Modifier.width(96.dp).fillMaxHeight())
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.width(96.dp).fillMaxHeight())
            }
            Box(
                Modifier
                    .fillMaxWidth()
                    .padding(top = 20.dp)
                    .height(1.dp)
                    .background(tokens.border),
            )
            repeat(8) { index ->
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(56.dp)
                        .bandReveal(5 + index, revealedMs),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    TileBox(Modifier.size(16.dp))
                    Spacer(Modifier.width(16.dp))
                    PillBar(Modifier.weight(3f).height(12.dp))
                    Spacer(Modifier.width(48.dp))
                    PillBar(Modifier.weight(2f).height(12.dp))
                    Spacer(Modifier.weight(2f))
                    PillBar(Modifier.size(88.dp, 24.dp))
                }
            }
        }
    }

    /**
     * Card/panel container isolating the diagonal shimmer wave in its own lightweight RenderNode
     * drawn via a single rounded-rect shader call (no `clipRRect` stencil pass, no offscreen FBO,
     * and zero re-recording of static placeholder bars).
     */
    @Composable
    private fun ShimmerSurface(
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
    private fun SkeletonTitle(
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
    private fun PillBar(modifier: Modifier) {
        Box(modifier.background(RosettaTheme.tokens.skeletonBar, PillShape))
    }

    @Composable
    private fun TileBox(modifier: Modifier) {
        Box(modifier.background(RosettaTheme.tokens.skeletonBar, TileShape))
    }

    private fun Modifier.bandReveal(index: Int, revealedMs: () -> Float): Modifier = graphicsLayer {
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
