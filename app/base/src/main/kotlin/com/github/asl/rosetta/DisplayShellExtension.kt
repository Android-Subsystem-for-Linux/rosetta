package com.github.asl.rosetta

import android.widget.FrameLayout
import androidx.compose.runtime.Composable

/**
 * Activity-scoped display coordinator implemented by `app/graphics` and exposed via
 * [MainShellHost.displayExtension] by `DisplayShellActivity` when the `graphics` feature split is
 * installed.
 */
interface DisplayShellExtension {
    val isTransitionBusy: Boolean
    val isExiting: Boolean
    val isCoveringEnter: Boolean

    fun syncSurfaceActive(active: Boolean)

    fun open(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    )

    fun openImmediate(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    )

    fun closeImmediate(model: MainViewModel, dashboardDark: Boolean)

    fun dispose()

    @Composable
    fun Content(
        active: MainViewModel.DisplayTarget?,
        showingDisplay: Boolean,
        model: MainViewModel,
        webContainer: FrameLayout,
    )
}
