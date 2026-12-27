package com.github.asl.rosetta.dashboard.launch

import android.animation.ValueAnimator
import android.graphics.Color
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.core.splashscreen.SplashScreenViewProvider
import com.github.asl.rosetta.ui.UiMotion.animateDuration
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Coordinates holding, aligning, cross-fading, and releasing the Android system splash layer. */
internal class SystemSplashHandoff(
    private val scope: CoroutineScope,
    private val onPortraitShown: () -> Unit,
    private val onReleased: () -> Unit,
) {
    private sealed interface Overlay {
        val provider: SplashScreenViewProvider

        class Holding(override val provider: SplashScreenViewProvider) : Overlay

        class Fading(override val provider: SplashScreenViewProvider) : Overlay
    }

    private var overlay: Overlay? = null
    private var fadeJob: Job? = null
    var iconOffsetX: Float = 0f
        private set
    var iconOffsetY: Float = 0f
        private set

    val isActive: Boolean
        get() = overlay != null

    fun take(
        provider: SplashScreenViewProvider,
        rootWidth: Int,
        rootHeight: Int,
        rootWindowX: Float,
        rootWindowY: Float,
        onHidePortrait: () -> Unit,
    ) {
        overlay = Overlay.Holding(provider)
        computeOffset(provider, rootWidth, rootHeight, rootWindowX, rootWindowY)
        onHidePortrait()
        provider.view.setBackgroundColor(Color.TRANSPARENT)
        val end = provider.iconAnimationStartMillis + provider.iconAnimationDurationMillis
        val waitMs = (end - System.currentTimeMillis()).coerceAtLeast(0L)
        if (waitMs == 0L || !ValueAnimator.areAnimatorsEnabled()) {
            fade()
        } else {
            fadeJob?.cancel()
            fadeJob = scope.launch(AndroidUiDispatcher.Main) {
                delay(waitMs.milliseconds)
                fade()
            }
        }
    }

    fun recomputeIfActive(
        rootWidth: Int,
        rootHeight: Int,
        rootWindowX: Float,
        rootWindowY: Float,
    ) {
        overlay?.provider?.let {
            computeOffset(it, rootWidth, rootHeight, rootWindowX, rootWindowY)
        }
    }

    /** Cross-fades the system icon to the matching portrait, then removes the system layer. */
    fun fade() {
        val active = overlay ?: return
        if (active is Overlay.Fading) return
        fadeJob?.cancel()
        fadeJob = null
        val provider = active.provider
        val icon = provider.iconView
        val finish = {
            provider.remove()
            overlay = null
            fadeJob = null
            onReleased()
        }
        onPortraitShown()
        if (icon.width == 0 || !ValueAnimator.areAnimatorsEnabled()) {
            finish()
            return
        }
        overlay = Overlay.Fading(provider)
        fadeJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(100L) { ms ->
                icon.alpha = (1f - ms / 100f).coerceIn(0f, 1f)
            }
            finish()
        }
    }

    fun dispose() {
        fadeJob?.cancel()
        fadeJob = null
        overlay?.provider?.remove()
        overlay = null
    }

    private fun computeOffset(
        provider: SplashScreenViewProvider,
        rootWidth: Int,
        rootHeight: Int,
        rootWindowX: Float,
        rootWindowY: Float,
    ) {
        val icon = provider.iconView
        if (icon.width <= 0 || icon.height <= 0) return
        val w = if (rootWidth > 0) rootWidth else provider.view.width
        val h = if (rootHeight > 0) rootHeight else provider.view.height
        if (w <= 0 || h <= 0) return
        val point = IntArray(2)
        icon.getLocationInWindow(point)
        val baseX: Float
        val baseY: Float
        if (rootWidth > 0) {
            baseX = rootWindowX
            baseY = rootWindowY
        } else {
            val host = IntArray(2)
            provider.view.getLocationInWindow(host)
            baseX = host[0].toFloat()
            baseY = host[1].toFloat()
        }
        iconOffsetX = point[0] - baseX + (icon.width - w) / 2f
        iconOffsetY = point[1] - baseY + (icon.height - h) / 2f
    }
}
