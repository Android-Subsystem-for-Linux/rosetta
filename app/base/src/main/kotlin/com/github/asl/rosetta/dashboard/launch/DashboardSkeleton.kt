package com.github.asl.rosetta.dashboard.launch

import android.animation.ValueAnimator
import android.graphics.Rect
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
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
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.PillBar
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.ShimmerPainter
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.ShimmerSurface
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.SkeletonTitle
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.TileBox
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.bandReveal
import com.github.asl.rosetta.ui.theme.RosettaTheme

/**
 * The containers page before it exists, laid out like the web UI's compact or expanded shell so
 * the launch screen can hand over to the real page in place.
 */
internal object DashboardSkeleton {
    internal fun isExpandedLayout(widthDp: Float, heightDp: Float): Boolean =
        widthDp >= 600f && heightDp >= 500f

    @Composable
    fun Content(
        windowWidthPx: Int,
        windowHeightPx: Int,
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
        val containerSize = LocalWindowInfo.current.containerSize
        val effectiveWidthPx = if (windowWidthPx > 0) windowWidthPx else containerSize.width
        val effectiveHeightPx = if (windowHeightPx > 0) windowHeightPx else containerSize.height
        val safeDensity = density.density.coerceAtLeast(1f)
        val widthDp = effectiveWidthPx / safeDensity
        val heightDp = effectiveHeightPx / safeDensity
        val expanded = isExpandedLayout(widthDp, heightDp)
        val wideSidebar = expanded && widthDp >= 840f

        val runShimmer = shimmering && ValueAnimator.areAnimatorsEnabled()
        val shimmerPhase: State<Float>? = if (runShimmer) {
            val transition = rememberInfiniteTransition(label = "skeleton_shimmer")
            transition.animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(
                        durationMillis = DashboardSkeletonPrimitives.SHIMMER_MS,
                        easing = LinearEasing,
                    ),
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
                DashboardSkeletonExpanded.Content(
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
            modifier = modifier.padding(start = 12.dp, top = 20.dp, end = 12.dp),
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
            shape = DashboardSkeletonPrimitives.CardShape,
            cornerRadius = DashboardSkeletonPrimitives.CardCornerRadius,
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
}
