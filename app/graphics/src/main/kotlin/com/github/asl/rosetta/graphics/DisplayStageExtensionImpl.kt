package com.github.asl.rosetta.graphics

import android.widget.FrameLayout
import androidx.compose.runtime.Composable
import com.github.asl.rosetta.DisplayStageExtension
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.sys.graphics.client.DisplayActivity
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

/** Activity-scoped display coordinator backing [DisplayDashboardActivity] in `split_graphics`. */
@ActivityScoped
class DisplayStageExtensionImpl @Inject constructor(
    private val activity: DisplayActivity,
    private val bars: WindowSystemBars,
    private val transitions: DisplayTransitionHost,
    private val prefs: DisplayPreferences,
) : DisplayStageExtension {
    private var activeDisplay: DisplayController? = null

    override val isTransitionBusy: Boolean get() = transitions.isBusy
    override val isExiting: Boolean get() = transitions.isExiting
    override val isCoveringEnter: Boolean get() = transitions.isCoveringEnter

    override fun syncSurfaceActive(active: Boolean) {
        activity.isDisplaySurfaceActive = active
    }

    override fun open(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        if (model.display.value != null) return
        transitions.enter(dark = dark, oled = oled) {
            activity.isDisplaySurfaceActive = true
            model.openDisplay(containerId, containerName, dark, oled)
        }
    }

    override fun openImmediate(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        transitions.dispose()
        activity.isDisplaySurfaceActive = true
        model.openDisplay(containerId, containerName, dark, oled)
    }

    override fun closeImmediate(model: MainViewModel, dashboardDark: Boolean) {
        transitions.dispose()
        if (model.display.value != null) {
            activeDisplay?.prepareExit()
            model.closeDisplay()
            activity.isDisplaySurfaceActive = false
            bars.applyDashboardBars(dashboardDark)
        }
    }

    override fun dispose() {
        transitions.dispose()
        activeDisplay = null
    }

    @Composable
    override fun Content(
        active: MainViewModel.DisplayTarget?,
        showingDisplay: Boolean,
        model: MainViewModel,
        webContainer: FrameLayout,
    ) {
        if (showingDisplay && active != null) {
            DisplayScreen.Route(
                activity = activity,
                bars = bars,
                prefs = prefs,
                target = active,
                suppressHud = transitions.isExiting,
                transitionCovering = transitions.isCoveringEnter,
                onReadyToReveal = {
                    transitions.revealDisplay(
                        onMidTransition = { activeDisplay?.applyImmersiveBars() },
                    )
                },
                onRequestExit = { exitDisplay(model, webContainer) },
                onController = { activeDisplay = it },
            )
        }
        transitions.Content()
    }

    private fun exitDisplay(model: MainViewModel, webContainer: FrameLayout) {
        if (model.display.value == null) return
        transitions.exit(
            dashboardContainer = webContainer,
            onPrepareExit = { activeDisplay?.prepareExit() },
            onCommitClose = {
                model.closeDisplay()
                activity.isDisplaySurfaceActive = false
            },
        )
    }
}
