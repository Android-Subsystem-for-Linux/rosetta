package com.github.rosetta.app.display

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.rosetta.app.R
import com.github.rosetta.app.dashboard.launch.DashboardLaunchScreen
import com.github.rosetta.app.dashboard.launch.DashboardStatusCapsule
import com.github.rosetta.app.ui.theme.RosettaTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Splash-aligned seamless transition overlay between Dashboard and hardware KMS Display.
 *
 * - Enter: holds a crisp snapshot of the Dashboard while `mSurfaceView` attaches and waits for the
 *   first presented guest frame (showing [DashboardStatusCapsule] only if slower than 300 ms), then
 *   expands & fades out (`260 ms`, [DashboardLaunchScreen.STANDARD]) while hiding system bars
 *   mid-flight.
 * - Exit: holds a snapshot of the live desktop while Display detaches and exposes the already-warm
 *   Dashboard underneath, then shrinks (`1.0 -> 0.94`), rounds corners (`0 -> 24 dp`), and fades out
 *   (`240 ms`) while restoring Dashboard system bars mid-flight.
 */
internal class DisplayTransitionOverlay(
    context: Context,
    private val scope: CoroutineScope,
    private val direction: Direction,
    private var picture: Bitmap?,
    private val dark: Boolean,
    private val oled: Boolean,
    private val insets: Insets,
) {
    enum class Direction { ENTER, EXIT }

    private val imageBitmap = picture?.asImageBitmap()
    private val capsuleState = DashboardStatusCapsule.State(
        statusLabel = context.getString(R.string.display_connecting),
        busy = true,
    )

    private var rootWidth by mutableIntStateOf(0)
    private var rootHeight by mutableIntStateOf(0)
    private var coverAlpha by mutableFloatStateOf(1f)
    private var coverScale by mutableFloatStateOf(1f)
    private var cornerDp by mutableFloatStateOf(0f)
    private var scrimAlpha by mutableFloatStateOf(0f)
    private var backdropAlpha by mutableFloatStateOf(if (direction == Direction.EXIT) 0.24f else 0f)

    private var capsuleVisible by mutableStateOf(false)
    private var capsuleAlpha by mutableFloatStateOf(0f)
    private var capsuleReveal by mutableFloatStateOf(0f)
    private var capsuleContentAlpha by mutableFloatStateOf(0f)

    private var statusDelayJob: Job? = null
    private var capsuleEnterJob: Job? = null
    private var animateJob: Job? = null
    private var disposed = false

    init {
        if (direction == Direction.ENTER) {
            statusDelayJob = scope.launch(AndroidUiDispatcher.Main) {
                delay(STATUS_DELAY_MS)
                showStatusCapsule()
            }
        }
    }

    /** Reveals the live Display surface underneath once its first frame is latched. */
    fun revealDisplay(onMidTransition: () -> Unit, onFinished: () -> Unit) {
        if (disposed || animateJob != null) return
        statusDelayJob?.cancel()
        capsuleEnterJob?.cancel()
        animateJob = scope.launch(AndroidUiDispatcher.Main) {
            // Wait one vsync frame so SurfaceFlinger latches the new SurfaceControl frame.
            withFrameNanos { }
            if (!ValueAnimator.areAnimatorsEnabled()) {
                onMidTransition()
                finish(onFinished)
                return@launch
            }
            var midFired = false
            DashboardLaunchScreen.animateDuration(ENTER_REVEAL_MS) { ms ->
                val t = DashboardLaunchScreen.STANDARD.transform(
                    DashboardLaunchScreen.phase(ms, 0f, ENTER_REVEAL_MS.toFloat()),
                )
                if (!midFired && ms >= ENTER_MID_BARS_MS) {
                    midFired = true
                    onMidTransition()
                }
                coverScale = 1f + 0.04f * t
                coverAlpha = 1f - t
                capsuleAlpha = (1f - DashboardLaunchScreen.phase(ms, 0f, 110f)).coerceIn(0f, 1f)
                capsuleContentAlpha = capsuleAlpha
            }
            if (!midFired) onMidTransition()
            finish(onFinished)
        }
    }

    /** Shrinks & fades the frozen desktop card to reveal the already-mounted Dashboard underneath. */
    fun revealDashboard(onMidTransition: () -> Unit, onFinished: () -> Unit) {
        if (disposed || animateJob != null) return
        animateJob = scope.launch(AndroidUiDispatcher.Main) {
            withFrameNanos { }
            if (!ValueAnimator.areAnimatorsEnabled()) {
                onMidTransition()
                finish(onFinished)
                return@launch
            }
            var midFired = false
            DashboardLaunchScreen.animateDuration(EXIT_REVEAL_MS) { ms ->
                val t = DashboardLaunchScreen.STANDARD.transform(
                    DashboardLaunchScreen.phase(ms, 0f, EXIT_REVEAL_MS.toFloat()),
                )
                if (!midFired && ms >= EXIT_MID_BARS_MS) {
                    midFired = true
                    onMidTransition()
                }
                coverScale = 1f - 0.06f * t
                cornerDp = 24f * t
                coverAlpha = 1f - DashboardLaunchScreen.phase(ms, 40f, EXIT_REVEAL_MS.toFloat())
                backdropAlpha = 0.24f * (1f - t)
            }
            if (!midFired) onMidTransition()
            finish(onFinished)
        }
    }

    fun dispose() {
        if (disposed) return
        disposed = true
        statusDelayJob?.cancel()
        capsuleEnterJob?.cancel()
        animateJob?.cancel()
        statusDelayJob = null
        capsuleEnterJob = null
        animateJob = null
        picture?.recycle()
        picture = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            val fallbackBg = if (direction ==
                Direction.ENTER
            ) {
                tokens.page
            } else {
                tokens.canvasBackdrop
            }
            Box(
                modifier = modifier
                    .fillMaxSize()
                    .pointerInput(Unit) {
                        awaitPointerEventScope {
                            while (true) awaitPointerEvent()
                        }
                    }
                    .onSizeChanged { sz ->
                        rootWidth = sz.width
                        rootHeight = sz.height
                    },
            ) {
                if (backdropAlpha > 0.001f) {
                    Canvas(Modifier.fillMaxSize()) {
                        drawRect(Color.Black.copy(alpha = backdropAlpha.coerceIn(0f, 1f)))
                    }
                }
                Canvas(
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer {
                            alpha = coverAlpha.coerceIn(0f, 1f)
                            scaleX = coverScale
                            scaleY = coverScale
                            if (cornerDp > 0.1f) {
                                shape = RoundedCornerShape(cornerDp.dp)
                                clip = true
                            }
                        },
                ) {
                    val bmp = imageBitmap
                    if (bmp != null && picture?.isRecycled == false) {
                        drawImage(
                            image = bmp,
                            dstSize = IntSize(size.width.toInt(), size.height.toInt()),
                        )
                        if (scrimAlpha > 0.001f) {
                            drawRect(tokens.page.copy(alpha = scrimAlpha.coerceIn(0f, 1f)))
                        }
                    } else {
                        drawRect(fallbackBg)
                    }
                }

                if (direction == Direction.ENTER && capsuleVisible) {
                    DashboardStatusCapsule.Content(
                        state = capsuleState,
                        windowWidthPx = rootWidth,
                        windowHeightPx = rootHeight,
                        insets = insets,
                        visible = true,
                        ready = true,
                        capsuleAlpha = { capsuleAlpha },
                        reveal = { capsuleReveal },
                        contentAlpha = { capsuleContentAlpha },
                        avatarAlpha = { capsuleContentAlpha },
                        morphTarget = null,
                        morphTargetRadiusPx = 0f,
                        morphProgress = { 0f },
                        onAvatarLayout = { _, _ -> },
                        onRetry = {},
                    )
                }
            }
        }
    }

    private fun showStatusCapsule() {
        if (disposed || animateJob != null) return
        capsuleVisible = true
        if (!ValueAnimator.areAnimatorsEnabled()) {
            scrimAlpha = SLOW_SCRIM
            capsuleAlpha = 1f
            capsuleReveal = 1f
            capsuleContentAlpha = 1f
            return
        }
        capsuleEnterJob = scope.launch(AndroidUiDispatcher.Main) {
            DashboardLaunchScreen.animateDuration(CAPSULE_ENTER_MS) { ms ->
                val settle = DashboardLaunchScreen.STANDARD.transform(
                    DashboardLaunchScreen.phase(ms, 0f, CAPSULE_ENTER_MS.toFloat()),
                )
                scrimAlpha = SLOW_SCRIM * DashboardLaunchScreen.phase(ms, 0f, 180f)
                capsuleAlpha = DashboardLaunchScreen.phase(ms, 0f, 120f)
                capsuleReveal = settle
                capsuleContentAlpha =
                    DashboardLaunchScreen.phase(ms, 100f, CAPSULE_ENTER_MS.toFloat())
            }
            capsuleEnterJob = null
        }
    }

    private fun finish(onFinished: () -> Unit) {
        animateJob = null
        dispose()
        onFinished()
    }

    private companion object {
        const val STATUS_DELAY_MS = 300L
        const val CAPSULE_ENTER_MS = 220L
        const val ENTER_REVEAL_MS = 260L
        const val ENTER_MID_BARS_MS = 100f
        const val EXIT_REVEAL_MS = 240L
        const val EXIT_MID_BARS_MS = 90f
        const val SLOW_SCRIM = 0.14f
    }
}
