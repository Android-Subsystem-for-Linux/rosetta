package com.github.asl.rosetta.dashboard

import android.app.Activity
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.union
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.core.graphics.Insets
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import com.github.asl.rosetta.dashboard.launch.DashboardLaunchScreen
import com.github.asl.rosetta.dashboard.launch.DashboardRestoreScreen

/** Shares one set of system and folding insets between native overlays and the dashboard CSS. */
internal object DashboardViewport {
    @Composable
    fun Observe(
        activity: Activity,
        host: DashboardHost,
        launch: DashboardLaunchScreen?,
        restore: DashboardRestoreScreen?,
    ) {
        val density = LocalDensity.current
        val direction = LocalLayoutDirection.current
        val bars = WindowInsets.systemBars.union(WindowInsets.displayCutout)
        val insets = Insets.of(
            bars.getLeft(density, direction),
            bars.getTop(density),
            bars.getRight(density, direction),
            bars.getBottom(density),
        )
        val imeBottom = WindowInsets.ime.getBottom(density)
        val layouts = remember(activity) {
            WindowInfoTracker.getOrCreate(activity).windowLayoutInfo(activity)
        }
        val layout by layouts.collectAsStateWithLifecycle(initialValue = null)
        val fold = layout?.displayFeatures?.filterIsInstance<FoldingFeature>()
            ?.firstOrNull { it.isSeparating }
        LaunchedEffect(insets, fold, launch, restore) {
            launch?.setSafeArea(insets, fold?.bounds)
            restore?.setSafeArea(insets)
        }
        val dark = isSystemInDarkTheme()
        LaunchedEffect(insets, imeBottom, fold, density, dark) {
            updateCss(host, insets, imeBottom, fold, density.density, density.fontScale, dark)
        }
    }

    internal fun buildInsetCss(bars: Insets, imeBottom: Int, density: Float): Map<String, String> {
        val safeDensity = if (density > 0f) density else 1f
        val imeOpen = imeBottom > 0
        val bottomCss = if (imeOpen) "0px" else "${bars.bottom / safeDensity}px"
        val imeHeightCss = if (imeOpen) "${imeBottom / safeDensity}px" else "0px"
        return mapOf(
            "--rosetta-inset-top" to "${bars.top / safeDensity}px",
            "--rosetta-inset-bottom" to bottomCss,
            "--rosetta-inset-left" to "${bars.left / safeDensity}px",
            "--rosetta-inset-right" to "${bars.right / safeDensity}px",
            "--rosetta-ime-height" to imeHeightCss,
        )
    }

    private fun updateCss(
        host: DashboardHost,
        bars: Insets,
        imeBottom: Int,
        fold: FoldingFeature?,
        density: Float,
        fontScale: Float,
        dark: Boolean,
    ) {
        val safeDensity = if (density > 0f) density else 1f
        val imeOpen = imeBottom > 0
        val insetCss = buildInsetCss(bars, imeBottom, safeDensity)
        val posture: String
        val hingeCss: Map<String, String>
        if (fold != null) {
            val bounds = fold.bounds
            posture = when (fold.orientation) {
                FoldingFeature.Orientation.VERTICAL -> "book"
                FoldingFeature.Orientation.HORIZONTAL -> "tabletop"
                else -> "flat"
            }
            hingeCss = mapOf(
                "--rosetta-hinge-left" to "${bounds.left / safeDensity}px",
                "--rosetta-hinge-width" to "${bounds.width() / safeDensity}px",
                "--rosetta-hinge-top" to "${bounds.top / safeDensity}px",
                "--rosetta-hinge-height" to "${bounds.height() / safeDensity}px",
            )
        } else {
            posture = "flat"
            hingeCss = mapOf(
                "--rosetta-hinge-left" to "50%",
                "--rosetta-hinge-width" to "0px",
                "--rosetta-hinge-top" to "0px",
                "--rosetta-hinge-height" to "0px",
            )
        }
        host.updateViewport(
            insets = insetCss,
            hinge = hingeCss,
            posture = posture,
            dark = dark,
            fontScale = fontScale,
            imeOpen = imeOpen,
        )
    }
}
