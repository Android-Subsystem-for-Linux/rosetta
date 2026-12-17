package com.github.asl.rosetta.dashboard.launch

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.RectF
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.DashboardBridge
import com.github.asl.rosetta.display.DisplayModifiers.consumeAllTouches
import com.github.asl.rosetta.ui.theme.RosettaTheme
import dev.chrisbanes.haze.HazeStyle
import dev.chrisbanes.haze.hazeEffect
import dev.chrisbanes.haze.hazeSource
import dev.chrisbanes.haze.rememberHazeState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Covers the page while it comes back from the background. The picture taken when the app left
 * continues the system's task snapshot. A page that has not painted again after [STATUS_DELAY] ms
 * gets the status capsule, which rises out of the bottom navigation and settles back onto it once
 * the page paints.
 */
internal class DashboardRestoreScreen(
    context: Context,
    private val scope: CoroutineScope,
    private val picture: Bitmap?,
    private val page: DashboardBridge.Frame,
) {
    private sealed interface Phase {
        data object WaitingDelay : Phase

        data object PendingLayout : Phase

        data class Entering(val onComplete: (() -> Unit)? = null) : Phase

        data object Showing : Phase

        data object Leaving : Phase

        data object Disposed : Phase
    }

    private val imageBitmap = picture?.asImageBitmap()
    private val capsuleState = DashboardStatusCapsule.State(
        statusLabel = context.getString(R.string.status_restoring_page),
        busy = true,
    )

    private var rootWidth by mutableIntStateOf(0)
    private var rootHeight by mutableIntStateOf(0)
    private var insets by mutableStateOf(Insets.NONE)
    private var rootAlpha by mutableFloatStateOf(1f)
    private var scrim by mutableFloatStateOf(0f)

    private var capsuleVisible by mutableStateOf(false)
    private var capsuleAlpha by mutableFloatStateOf(1f)
    private var capsuleReveal by mutableFloatStateOf(1f)
    private var capsuleContentAlpha by mutableFloatStateOf(1f)
    private var capsuleAvatarAlpha by mutableFloatStateOf(1f)
    private var morphTarget by mutableStateOf<RectF?>(null)
    private var morphProgress by mutableFloatStateOf(0f)

    private var phase: Phase = Phase.WaitingDelay
    private var phaseJob: Job? = null

    init {
        phaseJob = scope.launch(AndroidUiDispatcher.Main) {
            delay(STATUS_DELAY)
            enter()
        }
    }

    fun setSafeArea(bars: Insets) {
        insets = bars
    }

    /** The page painted: the capsule settles back onto the navigation and the cover fades. */
    fun reveal(done: () -> Unit) {
        when (phase) {
            Phase.Leaving, Phase.Disposed -> return

            is Phase.Entering -> {
                phase = Phase.Entering(onComplete = { reveal(done) })
                return
            }

            Phase.WaitingDelay,
            Phase.PendingLayout,
            Phase.Showing,
            -> {
                phaseJob?.cancel()
                phaseJob = null
            }
        }
        val status = capsuleVisible
        val nav = navigation()?.takeIf { status && !page.reduceMotion }
        val duration = when {
            page.reduceMotion -> 80L
            nav != null -> DashboardLaunchScreen.DOCK_MS
            status -> DashboardLaunchScreen.FADE_MS
            else -> PICTURE_FADE_MS
        }
        if (nav != null) {
            morphTarget = nav
        }
        leave(duration, done) { ms ->
            if (nav == null) {
                rootAlpha = 1f - ms / duration
            } else {
                morphProgress = DashboardLaunchScreen.STANDARD.transform(
                    DashboardLaunchScreen.phase(ms, 0f, 120f),
                )
                capsuleContentAlpha = 1f - DashboardLaunchScreen.phase(ms, 0f, 100f)
                capsuleAvatarAlpha = capsuleContentAlpha
                rootAlpha = 1f - DashboardLaunchScreen.phase(ms, 60f, 260f)
            }
        }
    }

    /** Fades out over the failure screen that takes its place. */
    fun dismiss(done: () -> Unit) {
        if (phase is Phase.Leaving || phase is Phase.Disposed) return
        phaseJob?.cancel()
        phaseJob = null
        leave(DashboardLaunchScreen.FADE_MS, done) { ms ->
            rootAlpha = 1f - ms / DashboardLaunchScreen.FADE_MS
        }
    }

    fun dispose() {
        phase = Phase.Disposed
        phaseJob?.cancel()
        phaseJob = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
                .fillMaxSize()
                .semantics { testTag = DashboardLaunchScreen.TAG_OVERLAY }
                .graphicsLayer { alpha = rootAlpha }
                .consumeAllTouches()
                .onSizeChanged { sz ->
                    rootWidth = sz.width
                    rootHeight = sz.height
                    if (phase is Phase.PendingLayout && sz.width > 0 && sz.height > 0) {
                        enter()
                    }
                },
        ) {
            SnapshotBackdrop(tokens.page)

            DashboardStatusCapsule.Content(
                state = capsuleState,
                windowWidthPx = rootWidth,
                windowHeightPx = rootHeight,
                insets = insets,
                visible = capsuleVisible,
                ready = true,
                capsuleAlpha = { capsuleAlpha },
                reveal = { capsuleReveal },
                contentAlpha = { capsuleContentAlpha },
                avatarAlpha = { capsuleAvatarAlpha },
                morphTarget = morphTarget,
                morphTargetRadiusPx = page.navRadius,
                morphProgress = { morphProgress },
                onAvatarLayout = { _, _ -> },
                onRetry = {},
            )
        }
    }

    @Composable
    private fun SnapshotBackdrop(pageColor: Color) {
        val bmp = imageBitmap
        if (bmp == null) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(pageColor),
            )
            return
        }
        val hazeState = rememberHazeState(blurEnabled = true)
        val blurStyle = remember(pageColor) {
            HazeStyle(
                backgroundColor = pageColor,
                tints = emptyList(),
                blurRadius = BLUR_RADIUS,
                noiseFactor = 0f,
            )
        }
        Canvas(
            modifier = Modifier
                .fillMaxSize()
                .hazeSource(hazeState),
        ) {
            if (hasMatchingSnapshot()) {
                drawImage(bmp)
            } else {
                drawRect(pageColor)
            }
        }
        Box(
            modifier = Modifier
                .fillMaxSize()
                .hazeEffect(state = hazeState, style = blurStyle) {
                    // Explicit true keeps real RenderScript blur active on API 29-30.
                    blurEnabled = true
                },
        )
        Canvas(Modifier.fillMaxSize()) {
            if (scrim > 0f && hasMatchingSnapshot()) {
                drawRect(pageColor.copy(alpha = scrim.coerceIn(0f, 1f)))
            }
        }
    }

    private fun hasMatchingSnapshot(): Boolean =
        picture != null && picture.width == rootWidth && picture.height == rootHeight

    private fun navigation(): RectF? = page.nav?.takeIf {
        page.compact && !it.isEmpty && page.viewWidth == rootWidth && page.viewHeight == rootHeight
    }

    private fun enter() {
        if (phase is Phase.Leaving || phase is Phase.Disposed) return
        if (rootWidth <= 0 || rootHeight <= 0) {
            phase = Phase.PendingLayout
            phaseJob = null
            return
        }
        if (!ValueAnimator.areAnimatorsEnabled()) {
            scrim = SCRIM
            capsuleVisible = true
            phase = Phase.Showing
            phaseJob = null
            return
        }
        val nav = navigation()?.takeIf { !page.reduceMotion }
        morphTarget = nav
        capsuleAlpha = 0f
        capsuleContentAlpha = 0f
        capsuleAvatarAlpha = 0f
        if (nav != null) {
            morphProgress = 1f
            capsuleReveal = 1f
        } else {
            morphProgress = 0f
            capsuleReveal = if (page.reduceMotion) 1f else 0f
        }
        capsuleVisible = true
        phase = Phase.Entering()
        phaseJob = scope.launch(AndroidUiDispatcher.Main) {
            DashboardLaunchScreen.animateDuration(ENTER_MS.toLong()) { ms ->
                scrim = SCRIM * DashboardLaunchScreen.phase(ms, 0f, 200f)
                val settle = DashboardLaunchScreen.STANDARD.transform(
                    DashboardLaunchScreen.phase(ms, 0f, ENTER_MS),
                )
                if (nav != null) {
                    capsuleAlpha = DashboardLaunchScreen.phase(ms, 0f, 80f)
                    morphProgress = 1f - settle
                } else {
                    capsuleAlpha = DashboardLaunchScreen.phase(ms, 0f, 120f)
                    if (!page.reduceMotion) capsuleReveal = settle
                }
                capsuleContentAlpha = DashboardLaunchScreen.phase(ms, 120f, ENTER_MS)
                capsuleAvatarAlpha = capsuleContentAlpha
            }
            val pending = (phase as? Phase.Entering)?.onComplete
            phaseJob = null
            phase = Phase.Showing
            pending?.invoke()
        }
    }

    private fun leave(duration: Long, done: () -> Unit, update: (ms: Float) -> Unit) {
        phase = Phase.Leaving
        if (!ValueAnimator.areAnimatorsEnabled()) {
            done()
            return
        }
        phaseJob = scope.launch(AndroidUiDispatcher.Main) {
            DashboardLaunchScreen.animateDuration(duration, update)
            phaseJob = null
            done()
        }
    }

    private companion object {
        const val STATUS_DELAY = 300L
        const val ENTER_MS = 240f
        const val PICTURE_FADE_MS = 120L
        const val SCRIM = 0.12f
        val BLUR_RADIUS = 8.dp
    }
}
