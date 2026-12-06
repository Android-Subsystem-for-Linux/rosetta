package com.github.rosetta.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.RectF
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.core.graphics.Insets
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

    private var enterPendingLayout = false
    private var statusDelayJob: Job? = null
    private var enterJob: Job? = null
    private var afterEnter: (() -> Unit)? = null
    private var leaveJob: Job? = null
    private var disposed = false

    init {
        statusDelayJob = scope.launch(AndroidUiDispatcher.Main) {
            delay(STATUS_DELAY)
            enter()
        }
    }

    fun setSafeArea(bars: Insets) {
        insets = bars
    }

    /** The page painted: the capsule settles back onto the navigation and the cover fades. */
    fun reveal(done: () -> Unit) {
        statusDelayJob?.cancel()
        if (leaveJob != null || disposed) return
        if (enterJob != null) {
            afterEnter = { reveal(done) }
            return
        }
        val status = capsuleVisible
        val nav = navigation()?.takeIf { status && !page.reduceMotion }
        val duration = when {
            page.reduceMotion -> 80L
            nav != null -> DOCK_MS
            status -> FADE_MS
            else -> PICTURE_FADE_MS
        }
        if (nav != null) {
            morphTarget = nav
        }
        leave(duration, done) { ms ->
            if (nav == null) {
                rootAlpha = 1f - ms / duration
            } else {
                morphProgress = STANDARD.transform(phase(ms, 0f, 120f))
                capsuleContentAlpha = 1f - phase(ms, 0f, 100f)
                capsuleAvatarAlpha = capsuleContentAlpha
                rootAlpha = 1f - phase(ms, 60f, 260f)
            }
        }
    }

    /** Fades out over the failure screen that takes its place. */
    fun dismiss(done: () -> Unit) {
        statusDelayJob?.cancel()
        afterEnter = null
        if (leaveJob != null || disposed) return
        leave(FADE_MS, done) { ms -> rootAlpha = 1f - ms / FADE_MS }
    }

    fun dispose() {
        disposed = true
        statusDelayJob?.cancel()
        enterJob?.cancel()
        leaveJob?.cancel()
        statusDelayJob = null
        enterJob = null
        leaveJob = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
                .fillMaxSize()
                .semantics { testTag = DashboardLaunchScreen.TAG_OVERLAY }
                .graphicsLayer { alpha = rootAlpha }
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        while (true) awaitPointerEvent()
                    }
                }
                .onSizeChanged { sz ->
                    rootWidth = sz.width
                    rootHeight = sz.height
                    if (enterPendingLayout && sz.width > 0 && sz.height > 0) {
                        enterPendingLayout = false
                        enter()
                    }
                },
        ) {
            Canvas(Modifier.fillMaxSize()) {
                val bmp = imageBitmap?.takeIf {
                    picture != null && picture.width == rootWidth && picture.height == rootHeight
                }
                if (bmp != null) {
                    drawImage(bmp)
                    if (scrim > 0f) {
                        drawRect(tokens.page.copy(alpha = scrim.coerceIn(0f, 1f)))
                    }
                } else {
                    drawRect(tokens.page)
                }
            }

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

    private fun navigation(): RectF? = page.nav?.takeIf {
        page.compact && !it.isEmpty && page.viewWidth == rootWidth && page.viewHeight == rootHeight
    }

    private fun enter() {
        if (disposed) return
        if (rootWidth <= 0 || rootHeight <= 0) {
            enterPendingLayout = true
            return
        }
        if (!ValueAnimator.areAnimatorsEnabled()) {
            scrim = SCRIM
            capsuleVisible = true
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
        enterJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(ENTER_MS.toLong()) { ms ->
                scrim = SCRIM * phase(ms, 0f, 200f)
                val settle = STANDARD.transform(phase(ms, 0f, ENTER_MS))
                if (nav != null) {
                    capsuleAlpha = phase(ms, 0f, 80f)
                    morphProgress = 1f - settle
                } else {
                    capsuleAlpha = phase(ms, 0f, 120f)
                    if (!page.reduceMotion) capsuleReveal = settle
                }
                capsuleContentAlpha = phase(ms, 120f, ENTER_MS)
                capsuleAvatarAlpha = capsuleContentAlpha
            }
            enterJob = null
            val next = afterEnter
            afterEnter = null
            next?.invoke()
        }
    }

    private fun leave(duration: Long, done: () -> Unit, update: (ms: Float) -> Unit) {
        if (!ValueAnimator.areAnimatorsEnabled()) return done()
        leaveJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(duration, update)
            leaveJob = null
            done()
        }
    }

    private suspend fun animateDuration(durationMs: Long, onFrame: (ms: Float) -> Unit) {
        if (durationMs <= 0L) {
            onFrame(0f)
            return
        }
        val target = durationMs.toFloat()
        onFrame(0f)
        var startNanos = Long.MIN_VALUE
        while (true) {
            val elapsedMs = withFrameNanos { frameNanos ->
                if (startNanos == Long.MIN_VALUE) {
                    startNanos = frameNanos
                    0f
                } else {
                    (frameNanos - startNanos) / 1_000_000f
                }
            }
            val clamped = elapsedMs.coerceAtMost(target)
            onFrame(clamped)
            if (clamped >= target) break
        }
    }

    private fun phase(value: Float, from: Float, to: Float): Float =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    private companion object {
        const val STATUS_DELAY = 300L
        const val ENTER_MS = 240f
        const val DOCK_MS = 320L
        const val FADE_MS = 260L
        const val PICTURE_FADE_MS = 120L
        const val SCRIM = 0.12f
        val STANDARD = CubicBezierEasing(0.2f, 0f, 0f, 1f)
    }
}
