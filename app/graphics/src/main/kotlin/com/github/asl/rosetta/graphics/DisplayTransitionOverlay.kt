package com.github.asl.rosetta.graphics

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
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
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.unit.IntSize
import androidx.core.graphics.Insets
import com.github.asl.rosetta.dashboard.launch.DashboardStatusCapsule
import com.github.asl.rosetta.ui.TouchModifiers.consumeAllTouches
import com.github.asl.rosetta.ui.UiMotion
import com.github.asl.rosetta.ui.theme.RosettaTheme
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Splash-aligned seamless enter transition overlay from Dashboard to hardware KMS Display.
 *
 * Holds a crisp snapshot of the Dashboard while `mSurfaceView` attaches and waits for the first
 * presented guest frame (showing [DashboardStatusCapsule] only if slower than 300 ms), then expands
 * & fades out (`260 ms`, [UiMotion.STANDARD]) while hiding system bars mid-flight.
 */
internal class DisplayTransitionOverlay(
    context: Context,
    private val scope: CoroutineScope,
    private var picture: Bitmap?,
    private val dark: Boolean,
    private val oled: Boolean,
    private val insets: Insets,
) {
    private var imageBitmap by mutableStateOf(picture?.asImageBitmap())
    private val capsuleState = DashboardStatusCapsule.State(
        statusLabel = context.getString(R.string.display_connecting),
        busy = true,
    )

    private var rootWidth by mutableIntStateOf(0)
    private var rootHeight by mutableIntStateOf(0)
    private var coverAlpha by mutableFloatStateOf(1f)
    private var coverScale by mutableFloatStateOf(1f)
    private var scrimAlpha by mutableFloatStateOf(0f)

    private var capsuleVisible by mutableStateOf(false)
    private var capsuleAlpha by mutableFloatStateOf(0f)
    private var capsuleReveal by mutableFloatStateOf(0f)
    private var capsuleContentAlpha by mutableFloatStateOf(0f)

    private var statusDelayJob: Job? = null
    private var capsuleEnterJob: Job? = null
    private var animateJob: Job? = null
    private var disposed = false

    init {
        statusDelayJob = scope.launch(AndroidUiDispatcher.Main) {
            delay(STATUS_DELAY)
            showStatusCapsule()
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
            UiMotion.animateDuration(ENTER_REVEAL_MS) { ms ->
                val t = UiMotion.STANDARD.transform(
                    UiMotion.phase(ms, 0f, ENTER_REVEAL_MS.toFloat()),
                )
                if (!midFired && ms >= ENTER_MID_BARS_MS) {
                    midFired = true
                    onMidTransition()
                }
                coverScale = 1f + 0.04f * t
                coverAlpha = 1f - t
                capsuleAlpha = (1f - UiMotion.phase(ms, 0f, 110f)).coerceIn(0f, 1f)
                capsuleContentAlpha = capsuleAlpha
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
        // Drop strong references without calling Bitmap.recycle() so HWUI/Compose RenderNodes
        // still rasterizing the final frame never touch a recycled SkBitmap; ART's
        // NativeAllocationRegistry reclaims the pixel buffer once detached.
        imageBitmap = null
        picture = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            Box(
                modifier = modifier
                    .fillMaxSize()
                    .consumeAllTouches()
                    .onSizeChanged { sz ->
                        rootWidth = sz.width
                        rootHeight = sz.height
                    },
            ) {
                Canvas(
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer {
                            alpha = coverAlpha.coerceIn(0f, 1f)
                            scaleX = coverScale
                            scaleY = coverScale
                        },
                ) {
                    val bmp = imageBitmap
                    if (bmp != null) {
                        drawImage(
                            image = bmp,
                            dstSize = IntSize(size.width.toInt(), size.height.toInt()),
                        )
                        if (scrimAlpha > 0.001f) {
                            drawRect(tokens.page.copy(alpha = scrimAlpha.coerceIn(0f, 1f)))
                        }
                    } else {
                        drawRect(tokens.page)
                    }
                }

                if (capsuleVisible) {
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
            UiMotion.animateDuration(CAPSULE_ENTER_MS) { ms ->
                val settle = UiMotion.STANDARD.transform(
                    UiMotion.phase(ms, 0f, CAPSULE_ENTER_MS.toFloat()),
                )
                scrimAlpha = SLOW_SCRIM * UiMotion.phase(ms, 0f, 180f)
                capsuleAlpha = UiMotion.phase(ms, 0f, 120f)
                capsuleReveal = settle
                capsuleContentAlpha =
                    UiMotion.phase(ms, 100f, CAPSULE_ENTER_MS.toFloat())
            }
            capsuleEnterJob = null
        }
    }

    private fun finish(onFinished: () -> Unit) {
        animateJob = null
        onFinished()
        dispose()
    }

    private companion object {
        val STATUS_DELAY = 300.milliseconds
        const val CAPSULE_ENTER_MS = 220L
        const val ENTER_REVEAL_MS = 260L
        const val ENTER_MID_BARS_MS = 100f
        const val SLOW_SCRIM = 0.14f
    }
}
