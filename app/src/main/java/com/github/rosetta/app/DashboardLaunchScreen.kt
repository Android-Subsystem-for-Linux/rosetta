package com.github.rosetta.app

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Color
import android.graphics.PointF
import android.graphics.Rect
import android.graphics.RectF
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.view.animation.LinearInterpolator
import android.view.animation.PathInterpolator
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreenViewProvider
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * Covers the dashboard from the system splash until its first page can take over. The portrait
 * gathers into a status capsule above a skeleton of the containers page, and the hand-off fades
 * the skeleton into the real page in place.
 */
internal class DashboardLaunchScreen(
    private val context: Context,
    fromSplash: Boolean,
    private val onSurface: () -> Unit,
    private val onRetry: () -> Unit,
) {
    private val handler = Handler(Looper.getMainLooper())
    private val density = context.resources.displayMetrics.density
    private val skeletonTitle = context.getString(R.string.containers)
    private val started = SystemClock.elapsedRealtime()

    private var stageRes = R.string.status_starting_engine
    private var rootWindowX = 0f
    private var rootWindowY = 0f
    private var rootWidth by mutableIntStateOf(0)
    private var rootHeight by mutableIntStateOf(0)
    private var skeletonTitleTop = 0f
    private var avatarCenter: Offset? = null
    private var avatarSizePx: Int = (54f * density).roundToInt()

    private var insets by mutableStateOf(Insets.NONE)
    private var hinge by mutableStateOf<Rect?>(null)
    private var capsuleState by mutableStateOf(DashboardStatusCapsule.State())
    private var shimmering by mutableStateOf(false)

    private var rootAlpha by mutableFloatStateOf(1f)
    private var skeletonRevealedMs by mutableFloatStateOf(
        if (fromSplash) 0f else Float.POSITIVE_INFINITY,
    )
    private var skeletonDim by mutableFloatStateOf(1f)
    private var titleShiftPx by mutableFloatStateOf(0f)

    private var coverVisible by mutableStateOf(fromSplash)
    private var coverAlpha by mutableFloatStateOf(if (fromSplash) 1f else 0f)

    private var portraitVisible by mutableStateOf(fromSplash)
    private var portraitAlpha by mutableFloatStateOf(1f)
    private var portraitTx by mutableFloatStateOf(0f)
    private var portraitTy by mutableFloatStateOf(0f)
    private var portraitScale by mutableFloatStateOf(1f)

    private var glintAlpha by mutableFloatStateOf(0f)
    private var glintX by mutableFloatStateOf(0f)
    private var glintY by mutableFloatStateOf(0f)

    private var capsuleVisible by mutableStateOf(!fromSplash)
    private var capsuleAlpha by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var capsuleReveal by mutableFloatStateOf(1f)
    private var capsuleContentAlpha by mutableFloatStateOf(1f)
    private var capsuleAvatarAlpha by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var morphTarget by mutableStateOf<RectF?>(null)
    private var morphTargetRadius by mutableFloatStateOf(0f)
    private var morphProgress by mutableFloatStateOf(0f)

    private var iconOffsetX = 0f
    private var iconOffsetY = 0f
    private var splash: SplashScreenViewProvider? = null
    private var splashExit: ValueAnimator? = null
    private var gathered = !fromSplash
    private var gatherDue = false
    private var gatherPendingLayout = false
    private var gathering: ValueAnimator? = null
    private var afterGather: (() -> Unit)? = null
    private var dimming: ValueAnimator? = null
    private var reveal: ValueAnimator? = null
    private var failedShown = false
    private var disposed = false

    private val gatherWhenDue = Runnable { gather() }
    private val releaseSplash = Runnable { fadeSystemSplash() }

    init {
        if (gathered) {
            onSurface()
        }
    }

    /** Starts, or after a failure restarts, preparing with [firstStage] in the capsule. */
    fun begin(firstStage: Int) {
        failedShown = false
        stageRes = firstStage
        val note = context.getString(R.string.status_image_hint)
            .takeIf { firstStage == R.string.status_loading_image }
        capsuleState = DashboardStatusCapsule.State(
            statusLabel = context.getString(firstStage),
            hint = note,
            fraction = null,
            busy = true,
            failure = null,
        )
        dim(1f)
        if (gathered) {
            shimmering = true
        } else {
            val due = started + GATHER_DELAY - SystemClock.elapsedRealtime()
            handler.removeCallbacks(gatherWhenDue)
            handler.postDelayed(gatherWhenDue, max(0L, due))
        }
    }

    fun stage(label: Int) {
        stageRes = label
        val note = context.getString(R.string.status_image_hint)
            .takeIf { label == R.string.status_loading_image }
        capsuleState = capsuleState.copy(
            statusLabel = context.getString(label),
            hint = note,
            fraction = null,
        )
    }

    fun progress(fraction: Float) {
        capsuleState = capsuleState.copy(fraction = fraction)
    }

    fun failed(error: Throwable) {
        handler.removeCallbacks(gatherWhenDue)
        failedShown = true
        whenGathered {
            shimmering = false
            dim(FAILED_DIM)
            capsuleState = DashboardStatusCapsule.State(
                statusLabel = context.getString(R.string.status_startup_failed),
                hint = null,
                fraction = null,
                busy = false,
                failure = DashboardStatusCapsule.Failure(
                    stageText = context.getString(
                        R.string.status_failed_stage,
                        context.getString(stageRes),
                    ),
                    detail = error.message ?: error.javaClass.name,
                ),
            )
        }
    }

    fun setSafeArea(bars: Insets, separatingHinge: Rect?) {
        insets = bars
        hinge = separatingHinge
        if (!gathered) {
            updateRestingPortraitOffset()
        }
    }

    fun takeSystemSplash(provider: SplashScreenViewProvider) {
        if (disposed || gathered || reveal != null) {
            provider.remove()
            return
        }
        splash = provider
        computeIconOffset(provider)
        portraitAlpha = 0f
        provider.view.setBackgroundColor(Color.TRANSPARENT)
        val end = provider.iconAnimationStartMillis + provider.iconAnimationDurationMillis
        val delay = (end - System.currentTimeMillis()).coerceAtLeast(0L)
        if (failedShown || delay == 0L || !ValueAnimator.areAnimatorsEnabled()) {
            fadeSystemSplash()
        } else {
            handler.postDelayed(releaseSplash, delay)
        }
    }

    /**
     * Hands over to the measured first page. On a compact portrait page whose h1 matches the
     * skeleton title, the title docks onto it and the capsule settles onto the bottom navigation
     * as the cover fades. Other layouts, prompts and pages ready before the gather fade through.
     */
    fun handOff(frame: DashboardBridge.Frame, onBars: () -> Unit, done: () -> Unit) {
        handler.removeCallbacks(gatherWhenDue)
        if (gathering != null) {
            afterGather = { handOff(frame, onBars, done) }
            return
        }
        fadeSystemSplash()
        shimmering = false
        if (!ValueAnimator.areAnimatorsEnabled()) {
            onBars()
            done()
            return
        }
        val titleTop = frame.titleTop
        val nav = frame.nav
        val docked = gathered && !frame.reduceMotion && frame.compact && hinge == null &&
            rootWidth < rootHeight && frame.title == skeletonTitle && titleTop != null &&
            nav != null
        val duration = when {
            frame.reduceMotion -> 80L
            docked -> DOCK_MS
            else -> FADE_MS
        }
        if (docked) {
            morphTarget = nav
            morphTargetRadius = frame.navRadius
        }
        var switchedBars = false
        reveal?.cancel()
        reveal = ValueAnimator.ofFloat(0f, duration.toFloat()).apply {
            this.duration = duration
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                when {
                    docked -> {
                        val settle = STANDARD.getInterpolation(phase(ms, 0f, 120f))
                        titleShiftPx = (titleTop - skeletonTitleTop) * settle
                        morphProgress = settle
                        capsuleContentAlpha = 1f - phase(ms, 0f, 100f)
                        capsuleAvatarAlpha = if (ms < 100f) 1f else 0f
                        rootAlpha = 1f - phase(ms, 60f, 260f)
                    }

                    frame.reduceMotion -> rootAlpha = 1f - it.animatedFraction

                    else -> {
                        rootAlpha = 1f - phase(it.animatedFraction, 0f, 0.7f)
                        if (!gathered) {
                            val settle = EMPHASIZED_DECELERATE.getInterpolation(it.animatedFraction)
                            portraitScale = 1f + 0.06f * settle
                        }
                    }
                }
                if (!switchedBars && rootAlpha < 0.5f) {
                    switchedBars = true
                    onBars()
                }
            }
            doOnEnd {
                reveal = null
                if (!switchedBars) onBars()
                done()
            }
            start()
        }
    }

    fun dispose() {
        disposed = true
        handler.removeCallbacks(gatherWhenDue)
        handler.removeCallbacks(releaseSplash)
        for (animator in listOf(gathering, reveal, dimming, splashExit)) {
            animator?.removeAllListeners()
            animator?.cancel()
        }
        gathering = null
        reveal = null
        dimming = null
        splashExit = null
        splash?.remove()
        splash = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
                .fillMaxSize()
                .semantics { testTag = TAG_OVERLAY }
                .graphicsLayer { alpha = rootAlpha }
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        while (true) awaitPointerEvent()
                    }
                }
                .onGloballyPositioned { coords ->
                    val pos = coords.positionInWindow()
                    val sz = coords.size
                    val changed = sz.width != rootWidth || sz.height != rootHeight ||
                        pos.x != rootWindowX || pos.y != rootWindowY
                    rootWindowX = pos.x
                    rootWindowY = pos.y
                    rootWidth = sz.width
                    rootHeight = sz.height
                    if (changed && !gathered) {
                        splash?.let(::computeIconOffset)
                        updateRestingPortraitOffset()
                    }
                    if (gatherPendingLayout && sz.width > 0 && sz.height > 0) {
                        gatherPendingLayout = false
                        gather()
                    }
                },
        ) {
            DashboardSkeleton.Content(
                insets = insets,
                hinge = hinge,
                shimmering = shimmering,
                revealedMs = { skeletonRevealedMs },
                dim = { skeletonDim },
                titleShiftPx = { titleShiftPx },
                onTitleTopChanged = { skeletonTitleTop = it },
            )

            if (coverVisible) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer { alpha = coverAlpha }
                        .background(tokens.splashBackground),
                )
            }

            DashboardStatusCapsule.Content(
                state = capsuleState,
                windowWidthPx = rootWidth,
                windowHeightPx = rootHeight,
                insets = insets,
                visible = capsuleVisible,
                capsuleAlpha = { capsuleAlpha },
                reveal = { capsuleReveal },
                contentAlpha = { capsuleContentAlpha },
                avatarAlpha = { capsuleAvatarAlpha },
                morphTarget = morphTarget,
                morphTargetRadiusPx = morphTargetRadius,
                morphProgress = { morphProgress },
                onAvatarLayout = { center, sizePx ->
                    avatarCenter = center
                    avatarSizePx = sizePx
                },
                onRetry = onRetry,
            )

            if (portraitVisible) {
                Image(
                    painter = painterResource(R.drawable.mascot_splash_still),
                    contentDescription = null,
                    contentScale = ContentScale.Fit,
                    modifier = Modifier
                        .align(Alignment.Center)
                        .size(PORTRAIT_DP.dp)
                        .graphicsLayer {
                            alpha = portraitAlpha
                            translationX = portraitTx
                            translationY = portraitTy
                            scaleX = portraitScale
                            scaleY = portraitScale
                        },
                )
            }

            if (glintAlpha > 0f) {
                Image(
                    painter = painterResource(R.drawable.launch_glint),
                    contentDescription = null,
                    modifier = Modifier
                        .size(GLINT_DP.dp)
                        .graphicsLayer {
                            alpha = glintAlpha
                            translationX = glintX
                            translationY = glintY
                            scaleX = 0.5f
                            scaleY = 0.5f
                        },
                )
            }
        }
    }

    private fun computeIconOffset(provider: SplashScreenViewProvider) {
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
        updateRestingPortraitOffset()
    }

    private fun updateRestingPortraitOffset() {
        if (rootWidth <= 0 || rootHeight <= 0) return
        val fold = hinge
        val artRight = fold?.takeIf { it.height() > it.width() }?.left ?: rootWidth
        val artBottom = fold?.takeIf { it.width() >= it.height() }?.top ?: rootHeight
        portraitTx = (artRight - rootWidth) / 2f + iconOffsetX
        portraitTy = (artBottom - rootHeight) / 2f + iconOffsetY
    }

    private fun dim(target: Float) {
        dimming?.cancel()
        if (rootWidth == 0 || !ValueAnimator.areAnimatorsEnabled()) {
            skeletonDim = target
            return
        }
        dimming = ValueAnimator.ofFloat(skeletonDim, target).apply {
            duration = 200L
            addUpdateListener { skeletonDim = it.animatedValue as Float }
            start()
        }
    }

    private fun whenGathered(action: () -> Unit) {
        if (gathered && gathering == null) return action()
        afterGather = action
        gather()
    }

    /** Cross-fades the system icon to the same still portrait, then removes the system layer. */
    private fun fadeSystemSplash() {
        handler.removeCallbacks(releaseSplash)
        val provider = splash ?: return
        if (splashExit != null) return
        val icon = provider.iconView
        val released = {
            provider.remove()
            splash = null
            splashExit = null
            if (gatherDue) gather()
        }
        portraitAlpha = 1f
        if (icon.width == 0 || !ValueAnimator.areAnimatorsEnabled()) return released()
        splashExit = ObjectAnimator.ofFloat(icon, View.ALPHA, 1f, 0f).apply {
            duration = 100L
            interpolator = LinearInterpolator()
            doOnEnd { released() }
            start()
        }
    }

    private fun expectedAvatarCenter(): PointF {
        avatarCenter?.let { return PointF(it.x, it.y) }
        val placement = DashboardStatusCapsule.computePlacement(rootWidth, density, insets)
        return PointF(
            placement.leftPx + 28f * density,
            rootHeight - placement.bottomMarginPx - 28f * density,
        )
    }

    /**
     * The portrait drops into the capsule's avatar along an arc while the pink cover clears and
     * the skeleton rows rise. A system icon still on screen is released first; it cannot move.
     */
    private fun gather() {
        handler.removeCallbacks(gatherWhenDue)
        if (gathered || disposed) return
        if (splash != null) {
            gatherDue = true
            fadeSystemSplash()
            return
        }
        if (rootWidth <= 0 || rootHeight <= 0) {
            gatherPendingLayout = true
            return
        }
        gathered = true
        gatherDue = false
        capsuleVisible = true
        if (!ValueAnimator.areAnimatorsEnabled()) return finishGather()
        capsuleReveal = 0f
        capsuleContentAlpha = 0f
        capsuleAlpha = 0f

        val baseX = rootWidth / 2f
        val baseY = rootHeight / 2f
        val start = PointF(baseX + portraitTx, baseY + portraitTy)
        val portraitPx = PORTRAIT_DP * density
        val glintPx = GLINT_DP * density
        val scale = avatarSizePx / portraitPx
        var surfaced = false

        gathering = ValueAnimator.ofFloat(0f, GATHER_MS).apply {
            duration = GATHER_MS.toLong()
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                val end = expectedAvatarCenter()
                coverAlpha = 1f - STANDARD.getInterpolation(phase(ms, 0f, 320f))
                skeletonRevealedMs = ms
                val t = STANDARD.getInterpolation(phase(ms, 0f, LAND_MS))
                val x = (1f - t * t) * start.x + t * t * end.x
                val y = (1f - t) * (1f - t) * start.y + (1f - (1f - t) * (1f - t)) * end.y
                portraitTx = x - baseX
                portraitTy = y - baseY
                portraitScale = 1f + (scale - 1f) * t
                if (!surfaced && ms >= 160f) {
                    surfaced = true
                    onSurface()
                }
                if (ms >= LAND_MS && portraitVisible) {
                    portraitVisible = false
                    capsuleAvatarAlpha = 1f
                }
                glintX = end.x + avatarSizePx * (0.26f - 0.5f) - glintPx / 2f
                glintY = end.y + avatarSizePx * (0.33f - 0.5f) - glintPx / 2f
                glintAlpha = (
                    phase(ms, LAND_MS - 20f, LAND_MS + 40f) -
                        phase(ms, LAND_MS + 40f, GATHER_MS)
                    ).coerceAtLeast(0f)
                capsuleAlpha = phase(ms, 200f, LAND_MS)
                capsuleReveal = STANDARD.getInterpolation(phase(ms, 240f, GATHER_MS))
                capsuleContentAlpha = phase(ms, LAND_MS, GATHER_MS)
            }
            doOnEnd {
                gathering = null
                finishGather()
            }
            start()
        }
    }

    private fun finishGather() {
        coverVisible = false
        portraitVisible = false
        glintAlpha = 0f
        skeletonRevealedMs = Float.POSITIVE_INFINITY
        capsuleReveal = 1f
        capsuleContentAlpha = 1f
        capsuleAlpha = 1f
        capsuleAvatarAlpha = 1f
        onSurface()
        val next = afterGather
        afterGather = null
        if (next != null) next() else shimmering = true
    }

    private fun phase(value: Float, from: Float, to: Float): Float =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    companion object {
        const val TAG_OVERLAY = "rosetta_dashboard_overlay"
        private const val PORTRAIT_DP = 288f
        const val GLINT_DP = 28f
        const val GATHER_DELAY = 900L
        const val GATHER_MS = 480f
        const val LAND_MS = 360f
        const val DOCK_MS = 320L
        const val FADE_MS = 260L
        const val FAILED_DIM = 0.4f
        val STANDARD = PathInterpolator(0.2f, 0f, 0f, 1f)
        val EMPHASIZED_DECELERATE = PathInterpolator(0.05f, 0.7f, 0.1f, 1f)
    }
}
