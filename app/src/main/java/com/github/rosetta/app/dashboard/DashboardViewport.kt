package com.github.rosetta.app.dashboard

import androidx.activity.ComponentActivity
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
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
import com.github.rosetta.app.dashboard.launch.DashboardLaunchScreen
import com.github.rosetta.app.dashboard.launch.DashboardRestoreScreen

/** Shares one set of system and folding insets between native overlays and the dashboard CSS. */
internal object DashboardViewport {
    @Composable
    fun Observe(
        activity: ComponentActivity,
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
        LaunchedEffect(insets, fold, density, dark) {
            updateCss(host, insets, fold, density.density, density.fontScale, dark)
        }
    }

    private fun updateCss(
        host: DashboardHost,
        bars: Insets,
        fold: FoldingFeature?,
        density: Float,
        fontScale: Float,
        dark: Boolean,
    ) {
        val insetCss = mapOf(
            "--rosetta-inset-top" to "${bars.top / density}px",
            "--rosetta-inset-bottom" to "${bars.bottom / density}px",
            "--rosetta-inset-left" to "${bars.left / density}px",
            "--rosetta-inset-right" to "${bars.right / density}px",
        )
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
                "--rosetta-hinge-left" to "${bounds.left / density}px",
                "--rosetta-hinge-width" to "${bounds.width() / density}px",
                "--rosetta-hinge-top" to "${bounds.top / density}px",
                "--rosetta-hinge-height" to "${bounds.height() / density}px",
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
        )
    }
}
