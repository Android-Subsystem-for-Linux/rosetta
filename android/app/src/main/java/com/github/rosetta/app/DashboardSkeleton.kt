package com.github.rosetta.app

import android.animation.ValueAnimator
import android.graphics.Rect
import android.view.animation.DecelerateInterpolator
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets

/**
 * The containers page before it exists, laid out like the web UI's compact or expanded shell so
 * the launch screen can hand over to the real page in place.
 */
internal object DashboardSkeleton {
    private const val BAND_DELAY = 24f
    private const val BAND_RISE = 200f
    private const val SHIMMER_MS = 1_600
    private val RISE = DecelerateInterpolator(1.6f)
    private val PillShape = RoundedCornerShape(999.dp)
    private val TileShape = RoundedCornerShape(5.dp)
    private val CardShape = RoundedCornerShape(24.dp)
    private val PanelShape = RoundedCornerShape(16.dp)

    @Composable
    fun Content(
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
        val runShimmer = shimmering && ValueAnimator.areAnimatorsEnabled()
        val shimmerProgress = if (runShimmer) {
            val transition = rememberInfiniteTransition(label = "skeleton_shimmer")
            val progress by transition.animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(durationMillis = SHIMMER_MS, easing = LinearEasing),
                    repeatMode = RepeatMode.Restart,
                ),
                label = "shimmer_phase",
            )
            progress
        } else {
            0f
        }

        val padLeft = with(density) { insets.left.toDp() }
        val padTop = with(density) { insets.top.toDp() }
        val padRight = with(density) { insets.right.toDp() }
        val padBottom = with(density) { insets.bottom.toDp() }

        BoxWithConstraints(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.page)
                .clearAndSetSemantics {}
                .drawWithContent {
                    val drawBody: () -> Unit = {
                        drawContent()
                        if (runShimmer && size.width > 0f && size.height > 0f) {
                            val band = size.width * 0.6f
                            val tx = -band + (size.width + band * 2f) * shimmerProgress
                            val ink = tokens.skeletonBar.copy(
                                alpha = (tokens.skeletonBar.alpha * dim()).coerceIn(0f, 1f),
                            )
                            val brush = Brush.linearGradient(
                                colorStops = arrayOf(
                                    0f to Color.Transparent,
                                    0.5f to ink,
                                    1f to Color.Transparent,
                                ),
                                start = Offset(0f, 0f),
                                end = Offset(band, 0f),
                            )
                            withTransform({
                                translate(left = tx, top = 0f)
                                rotate(degrees = 20f, pivot = Offset.Zero)
                            }) {
                                drawRect(
                                    brush = brush,
                                    topLeft = Offset(-size.height, -size.width),
                                    size = size.copy(
                                        width = size.width + size.height * 2f,
                                        height = size.height + size.width * 2f,
                                    ),
                                    blendMode = BlendMode.SrcAtop,
                                )
                            }
                        }
                    }
                    if (hinge != null) {
                        clipRect(
                            left = hinge.left.toFloat(),
                            top = hinge.top.toFloat(),
                            right = hinge.right.toFloat(),
                            bottom = hinge.bottom.toFloat(),
                            clipOp = ClipOp.Difference,
                        ) { drawBody() }
                    } else {
                        drawBody()
                    }
                },
        ) {
            val expanded = maxWidth >= 600.dp
            val wideSidebar = maxWidth >= 840.dp
            val contentModifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    alpha = dim()
                    compositingStrategy = if (runShimmer) {
                        CompositingStrategy.Offscreen
                    } else {
                        CompositingStrategy.Auto
                    }
                }
                .padding(start = padLeft, top = padTop, end = padRight, bottom = padBottom)

            if (expanded) {
                ExpandedSkeleton(
                    wideSidebar = wideSidebar,
                    revealedMs = revealedMs,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
                    modifier = contentModifier,
                )
            } else {
                CompactSkeleton(
                    revealedMs = revealedMs,
                    titleShiftPx = titleShiftPx,
                    onTitleTopChanged = onTitleTopChanged,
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
        modifier: Modifier = Modifier,
    ) {
        Column(
            modifier = modifier.padding(start = 12.dp, top = 44.dp, end = 12.dp),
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
                PillBar(Modifier.size(150.dp, 33.dp))
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.size(33.dp, 33.dp))
            }

            // Subtitle.
            PillBar(
                Modifier
                    .padding(top = 8.dp)
                    .size(200.dp, 12.dp)
                    .bandReveal(1, revealedMs),
            )

            // Total, running and stopped counts.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 9.dp)
                    .height(14.dp)
                    .bandReveal(2, revealedMs),
            ) {
                Spacer(Modifier.width(3.dp))
                PillBar(Modifier.width(55.dp).fillMaxHeight())
                Spacer(Modifier.width(20.dp))
                PillBar(Modifier.width(73.dp).fillMaxHeight())
                Spacer(Modifier.width(20.dp))
                PillBar(Modifier.width(74.dp).fillMaxHeight())
            }

            // Search + filter, sort and view buttons.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 29.dp)
                    .height(33.dp)
                    .bandReveal(3, revealedMs),
            ) {
                PillBar(Modifier.weight(1f).fillMaxHeight())
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.width(33.dp).fillMaxHeight())
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.width(89.dp).fillMaxHeight())
                Spacer(Modifier.width(8.dp))
                PillBar(Modifier.width(75.dp).fillMaxHeight())
            }

            // Page range.
            PillBar(
                Modifier
                    .align(Alignment.End)
                    .padding(top = 10.dp, end = 3.dp)
                    .size(41.dp, 10.dp)
                    .bandReveal(4, revealedMs),
            )

            CompactContainerCard(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 27.dp, end = 7.dp)
                    .bandReveal(5, revealedMs),
            )
            CompactContainerCard(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 12.dp, end = 7.dp)
                    .bandReveal(6, revealedMs),
            )
            CompactContainerCard(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 7.dp, top = 12.dp, end = 7.dp)
                    .bandReveal(7, revealedMs),
            )
        }
    }

    @Composable
    private fun CompactContainerCard(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Column(
            modifier = modifier
                .background(tokens.card, CardShape)
                .border(1.dp, tokens.border, CardShape)
                .padding(start = 13.dp, top = 8.dp, end = 13.dp, bottom = 13.dp),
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
            PillBar(Modifier.padding(top = 13.dp).size(167.dp, 12.dp))
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 11.dp).height(24.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                PillBar(Modifier.size(41.dp, 12.dp))
                Spacer(Modifier.width(74.dp))
                PillBar(Modifier.width(123.dp).fillMaxHeight())
            }
            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
            ) {
                PillBar(Modifier.size(53.dp, 12.dp))
                Spacer(Modifier.width(63.dp))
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
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val sidebarWidth = if (wideSidebar) 288.dp else 64.dp
        Box(modifier = modifier) {
            Row(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(bottom = 32.dp),
            ) {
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

                Column(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .padding(top = 8.dp, bottom = 8.dp, end = 8.dp)
                        .background(tokens.card, PanelShape)
                        .border(1.dp, tokens.border, PanelShape)
                        .padding(20.dp),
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
                    fontFamily = FontFamily.SansSerif,
                    fontWeight = FontWeight.Bold,
                    fontSize = with(density) { sizeDp.toSp() },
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
            RISE.getInterpolation(((ms - index * BAND_DELAY) / BAND_RISE).coerceIn(0f, 1f))
        }
        alpha = shown
        translationY = (1f - shown) * 4.dp.toPx()
    }
}
