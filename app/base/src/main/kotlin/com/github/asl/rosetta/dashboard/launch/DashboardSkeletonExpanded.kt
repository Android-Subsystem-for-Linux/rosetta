package com.github.asl.rosetta.dashboard.launch

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.PillBar
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.ShimmerPainter
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.ShimmerSurface
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.SkeletonTitle
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.TileBox
import com.github.asl.rosetta.dashboard.launch.DashboardSkeletonPrimitives.bandReveal
import com.github.asl.rosetta.ui.theme.RosettaTheme

/** Expanded (tablet/landscape) containers page skeleton layout. */
internal object DashboardSkeletonExpanded {
    @Composable
    fun Content(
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
                Sidebar(
                    sidebarWidth = sidebarWidth,
                    wideSidebar = wideSidebar,
                    revealedMs = revealedMs,
                )
                MainPanel(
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
    private fun Sidebar(sidebarWidth: Dp, wideSidebar: Boolean, revealedMs: () -> Float) {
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
    private fun MainPanel(
        revealedMs: () -> Float,
        titleShiftPx: () -> Float,
        onTitleTopChanged: (Float) -> Unit,
        shimmerPainter: ShimmerPainter,
        shimmerPhase: State<Float>?,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        ShimmerSurface(
            shape = DashboardSkeletonPrimitives.PanelShape,
            cornerRadius = DashboardSkeletonPrimitives.PanelCornerRadius,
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
}
