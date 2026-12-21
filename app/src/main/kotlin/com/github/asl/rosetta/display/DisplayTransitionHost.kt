package com.github.asl.rosetta.display

import android.animation.ValueAnimator
import android.graphics.Bitmap
import android.graphics.Outline
import android.view.View
import android.view.ViewOutlineProvider
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.lifecycle.lifecycleScope
import com.github.asl.foundation.QueuedWork
import com.github.asl.rosetta.dashboard.DashboardHost
import com.github.asl.rosetta.ui.UiMotion
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject
import kotlin.coroutines.resume
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Coordinates the coroutine-driven seamless transitions between the WebView Dashboard and the
 * full-screen hardware KMS Display surface.
 */
@ActivityScoped
class DisplayTransitionHost @Inject constructor(
    private val activity: ComponentActivity,
    private val host: DashboardHost,
    private val bars: WindowSystemBars,
) {
    sealed interface State {
        data object Idle : State

        data object Entering : State

        data object Exiting : State
    }

    var state: State by mutableStateOf(State.Idle)
        private set

    val isBusy: Boolean get() = state !is State.Idle
    val isExiting: Boolean get() = state is State.Exiting
    val isCoveringEnter: Boolean get() = state is State.Entering

    private var enterOverlay by mutableStateOf<DisplayTransitionOverlay?>(null)
    private var transitionJob: Job? = null

    @Composable
    fun Content() {
        enterOverlay?.Content()
    }

    fun enter(dark: Boolean, oled: Boolean, onCommitOpen: () -> Unit) {
        if (state !is State.Idle) return
        state = State.Entering
        val scope = activity.lifecycleScope
        transitionJob = scope.launch(AndroidUiDispatcher.Main) {
            var committed = false
            try {
                val picture = captureDashboardPixels()
                val overlay = DisplayTransitionOverlay(
                    context = activity,
                    scope = scope,
                    picture = picture,
                    dark = dark,
                    oled = oled,
                    insets = bars.currentInsets(),
                )
                val previous = enterOverlay
                enterOverlay = overlay
                previous?.dispose()
                // Wait two vsyncs so SurfaceFlinger latches the opaque Dashboard cover before
                // hiding system bars and revealing the Display surface underneath.
                withFrameNanos { }
                withFrameNanos { }
                bars.enterImmersive()
                committed = true
                onCommitOpen()
            } finally {
                if (!committed && state is State.Entering) {
                    val previous = enterOverlay
                    enterOverlay = null
                    previous?.dispose()
                    state = State.Idle
                }
            }
        }
    }

    fun revealDisplay(onMidTransition: () -> Unit) {
        val overlay = enterOverlay
        if (overlay == null) {
            onMidTransition()
            return
        }
        overlay.revealDisplay(
            onMidTransition = onMidTransition,
            onFinished = {
                if (enterOverlay === overlay) {
                    enterOverlay = null
                    state = State.Idle
                }
            },
        )
    }

    fun exit(
        dashboardContainer: FrameLayout,
        onPrepareExit: () -> Unit,
        onCommitClose: () -> Unit,
    ) {
        if (state is State.Exiting) return
        transitionJob?.cancel()
        transitionJob = null
        val previous = enterOverlay
        enterOverlay = null
        previous?.dispose()
        state = State.Exiting
        onPrepareExit()
        transitionJob = activity.lifecycleScope.launch(AndroidUiDispatcher.Main) {
            animateDashboardRise(dashboardContainer)
            // Wait two vsyncs so SurfaceFlinger latches the 100% opaque Dashboard before tearing
            // down the hardware Display surface and ASurfaceControl underneath.
            withFrameNanos { }
            withFrameNanos { }
            onCommitClose()
            state = State.Idle
            bars.applyDashboardBars(host.pageDark)
        }
    }

    fun dispose() {
        transitionJob?.cancel()
        transitionJob = null
        val previous = enterOverlay
        enterOverlay = null
        previous?.dispose()
        state = State.Idle
    }

    /**
     * Raises the already-warm WebView directly above the still-live hardware Display surface.
     * Keeping `mSurfaceView` visible until Dashboard is 100% opaque avoids `PixelCopy(window)`
     * failing to capture child `ASurfaceControl` layers and eliminates black/blank exit frames.
     */
    private suspend fun animateDashboardRise(container: FrameLayout) {
        val pageColor = RosettaTheme.tokensFor(host.pageDark, host.pageOled).page.toArgb()
        container.setBackgroundColor(pageColor)
        val maxCornerPx = EXIT_CORNER_DP * activity.resources.displayMetrics.density
        var currentCornerPx = maxCornerPx
        container.outlineProvider = object : ViewOutlineProvider() {
            override fun getOutline(view: View, outline: Outline) {
                outline.setRoundRect(0, 0, view.width, view.height, currentCornerPx)
            }
        }
        container.clipToOutline = true
        container.pivotX = container.width / 2f
        container.pivotY = container.height / 2f
        container.scaleX = EXIT_START_SCALE
        container.scaleY = EXIT_START_SCALE
        // Non-zero 1/255 alpha ensures ViewRootImpl includes WebView in Draw traversal so Chromium
        // submits a fresh compositor frame before the visible fade begins, while remaining invisible.
        container.alpha = EXIT_WARMUP_ALPHA
        container.setLayerType(View.LAYER_TYPE_HARDWARE, null)
        container.visibility = View.VISIBLE
        container.invalidate()

        try {
            host.awaitVisualStateReady(EXIT_VISUAL_STATE_TIMEOUT_MS)
            withFrameNanos { }

            if (!ValueAnimator.areAnimatorsEnabled()) {
                bars.applyDashboardBars(host.pageDark)
                return
            }
            var midFired = false
            UiMotion.animateDuration(EXIT_REVEAL_MS) { ms ->
                val t = UiMotion.STANDARD.transform(
                    UiMotion.phase(ms, 0f, EXIT_REVEAL_MS.toFloat()),
                )
                if (!midFired && ms >= EXIT_MID_BARS_MS) {
                    midFired = true
                    bars.applyDashboardBars(host.pageDark)
                }
                val scale = EXIT_START_SCALE + (1f - EXIT_START_SCALE) * t
                currentCornerPx = maxCornerPx * (1f - t)
                container.scaleX = scale
                container.scaleY = scale
                container.alpha = t.coerceIn(0f, 1f)
                container.invalidateOutline()
            }
            if (!midFired) bars.applyDashboardBars(host.pageDark)
        } finally {
            resetContainerTransform(container)
        }
    }

    private fun resetContainerTransform(container: FrameLayout) {
        container.alpha = 1f
        container.scaleX = 1f
        container.scaleY = 1f
        container.clipToOutline = false
        container.outlineProvider = ViewOutlineProvider.BACKGROUND
        container.setLayerType(View.LAYER_TYPE_NONE, null)
    }

    private suspend fun captureDashboardPixels(): Bitmap? =
        withTimeoutOrNull(PIXEL_COPY_TIMEOUT_MS.milliseconds) {
            suspendCancellableCoroutine { cont ->
                host.capturePixels(activity.window, QueuedWork.handler) { bmp ->
                    if (cont.isActive) cont.resume(bmp) else bmp?.recycle()
                }
            }
        }

    private companion object {
        const val PIXEL_COPY_TIMEOUT_MS = 120L
        const val EXIT_VISUAL_STATE_TIMEOUT_MS = 180L
        const val EXIT_REVEAL_MS = 220L
        const val EXIT_MID_BARS_MS = 90f
        const val EXIT_START_SCALE = 0.94f
        const val EXIT_CORNER_DP = 24f
        const val EXIT_WARMUP_ALPHA = 0.004f
    }
}
