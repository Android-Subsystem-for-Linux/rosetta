package com.github.asl.rosetta.dashboard.launch

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Color
import android.graphics.PointF
import android.graphics.Rect
import android.graphics.RectF
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.AndroidUiDispatcher
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreenViewProvider
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.DashboardBridge
import com.github.asl.rosetta.ui.theme.RosettaTheme
import kotlin.math.roundToInt
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Covers the dashboard from the system splash until its first page can take over. The portrait
 * gathers into a status capsule above a skeleton of the containers page, and the hand-off fades
 * the skeleton into the real page in place.
 */
internal class DashboardLaunchScreen(
    private val context: Context,
    private val scope: CoroutineScope,
    fromSplash: Boolean,
    private val onSurface: () -> Unit,
    private val onRetry: () -> Unit,
) {
    private sealed interface Phase {
        data object SplashHold : Phase

        data class AwaitingSplashExit(val afterGather: (() -> Unit)? = null) : Phase

        data class AwaitingLayout(val afterGather: (() -> Unit)? = null) : Phase

        data class Gathering(val afterGather: (() -> Unit)? = null) : Phase

        data object Gathered : Phase

        data object Revealing : Phase

        data object Disposed : Phase
    }

    private sealed interface SplashOverlay {
        val provider: SplashScreenViewProvider

        class Holding(override val provider: SplashScreenViewProvider) : SplashOverlay

        class Fading(override val provider: SplashScreenViewProvider) : SplashOverlay
    }

    private val density: Float
        get() = context.resources.displayMetrics.density
    private val skeletonTitle = context.getString(R.string.containers)
    private val firstFrame = CompletableDeferred<Unit>()

    private var stageRes = R.string.status_starting_engine
    private var rootWindowX = 0f
    private var rootWindowY = 0f
    private var rootWidth by mutableIntStateOf(0)
    private var rootHeight by mutableIntStateOf(0)
    private var skeletonTitleTop = 0f
    private var avatarCenter: Offset? = null
    private var avatarSizePx: Int = 0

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

    // Mounted alongside the splash cover so gather() animates pure layer properties with zero
    // cold composition or vector-decode stall on frame 0.
    private var glintVisible by mutableStateOf(fromSplash)
    private var glintAlpha by mutableFloatStateOf(0f)
    private var glintX by mutableFloatStateOf(0f)
    private var glintY by mutableFloatStateOf(0f)

    private var capsuleReady by mutableStateOf(!fromSplash)
    private var capsuleAlpha by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var capsuleReveal by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var capsuleContentAlpha by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var capsuleAvatarAlpha by mutableFloatStateOf(if (fromSplash) 0f else 1f)
    private var morphTarget by mutableStateOf<RectF?>(null)
    private var morphTargetRadius by mutableFloatStateOf(0f)
    private var morphProgress by mutableFloatStateOf(0f)

    private var iconOffsetX = 0f
    private var iconOffsetY = 0f
    private var phase: Phase = if (fromSplash) Phase.SplashHold else Phase.Gathered
    private var phaseJob: Job? = null
    private var splash: SplashOverlay? = null
    private var splashJob: Job? = null
    private var dimJob: Job? = null

    private val isBeforeGather: Boolean
        get() = phase is Phase.SplashHold ||
            phase is Phase.AwaitingSplashExit ||
            phase is Phase.AwaitingLayout

    init {
        if (phase is Phase.Gathered) {
            onSurface()
        }
    }

    /** Starts, or after a failure restarts, preparing with [firstStage] in the capsule. */
    fun begin(firstStage: Int) {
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
        when (phase) {
            Phase.Gathered -> shimmering = true

            Phase.SplashHold -> {
                phaseJob?.cancel()
                phaseJob = scope.launch(AndroidUiDispatcher.Main) {
                    // Count the hold after the first composed frame is attached so cold startup
                    // work cannot expire the delay before takeSystemSplash() arrives.
                    firstFrame.await()
                    delay(GATHER_DELAY)
                    gather()
                }
            }

            is Phase.AwaitingSplashExit,
            is Phase.AwaitingLayout,
            is Phase.Gathering,
            Phase.Revealing,
            Phase.Disposed,
            -> Unit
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
        if (phase is Phase.SplashHold) {
            phaseJob?.cancel()
            phaseJob = null
        }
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
        if (isBeforeGather) {
            updateRestingPortraitOffset()
        }
    }

    fun takeSystemSplash(provider: SplashScreenViewProvider) {
        if (phase !is Phase.SplashHold) {
            provider.remove()
            return
        }
        splash = SplashOverlay.Holding(provider)
        computeIconOffset(provider)
        portraitAlpha = 0f
        provider.view.setBackgroundColor(Color.TRANSPARENT)
        val end = provider.iconAnimationStartMillis + provider.iconAnimationDurationMillis
        val waitMs = (end - System.currentTimeMillis()).coerceAtLeast(0L)
        if (waitMs == 0L || !ValueAnimator.areAnimatorsEnabled()) {
            fadeSystemSplash()
        } else {
            splashJob?.cancel()
            splashJob = scope.launch(AndroidUiDispatcher.Main) {
                delay(waitMs)
                fadeSystemSplash()
            }
        }
    }

    /**
     * Hands over to the measured first page. On a compact portrait page whose h1 matches the
     * skeleton title, the title docks onto it and the capsule settles onto the bottom navigation
     * as the cover fades. Other layouts, prompts and pages ready before the gather fade through.
     */
    fun handOff(frame: DashboardBridge.Frame, onBars: () -> Unit, done: () -> Unit) {
        when (phase) {
            Phase.Revealing, Phase.Disposed -> return

            is Phase.Gathering -> {
                phase = Phase.Gathering(afterGather = { handOff(frame, onBars, done) })
                return
            }

            Phase.SplashHold,
            is Phase.AwaitingSplashExit,
            is Phase.AwaitingLayout,
            Phase.Gathered,
            -> Unit
        }
        val wasGathered = phase is Phase.Gathered
        phaseJob?.cancel()
        phaseJob = null
        phase = Phase.Revealing
        fadeSystemSplash()
        shimmering = false
        if (!ValueAnimator.areAnimatorsEnabled()) {
            onBars()
            done()
            return
        }
        val titleTop = frame.titleTop
        val nav = frame.nav
        val docked = wasGathered && !frame.reduceMotion && frame.compact && hinge == null &&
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
        phaseJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(duration) { ms ->
                val fraction = if (duration > 0L) (ms / duration).coerceIn(0f, 1f) else 1f
                when {
                    docked -> {
                        val settle = STANDARD.transform(phase(ms, 0f, 120f))
                        titleShiftPx = (titleTop - skeletonTitleTop) * settle
                        morphProgress = settle
                        capsuleContentAlpha = 1f - phase(ms, 0f, 100f)
                        capsuleAvatarAlpha = if (ms < 100f) 1f else 0f
                        rootAlpha = 1f - phase(ms, 60f, 260f)
                    }

                    frame.reduceMotion -> rootAlpha = 1f - fraction

                    else -> {
                        rootAlpha = 1f - phase(fraction, 0f, 0.7f)
                        if (!wasGathered) {
                            val settle = EMPHASIZED_DECELERATE.transform(fraction)
                            portraitScale = 1f + 0.06f * settle
                        }
                    }
                }
                if (!switchedBars && rootAlpha < 0.5f) {
                    switchedBars = true
                    onBars()
                }
            }
            phaseJob = null
            if (!switchedBars) onBars()
            done()
        }
    }

    fun dispose() {
        phase = Phase.Disposed
        phaseJob?.cancel()
        phaseJob = null
        splashJob?.cancel()
        splashJob = null
        dimJob?.cancel()
        dimJob = null
        splash?.provider?.remove()
        splash = null
    }

    @Composable
    fun Content(modifier: Modifier = Modifier) {
        LaunchedEffect(Unit) {
            withFrameNanos {}
            firstFrame.complete(Unit)
        }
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
                    if (changed && isBeforeGather) {
                        splash?.provider?.let(::computeIconOffset)
                        updateRestingPortraitOffset()
                    }
                    val awaiting = phase as? Phase.AwaitingLayout
                    if (awaiting != null && sz.width > 0 && sz.height > 0) {
                        gather(awaiting.afterGather)
                    }
                },
        ) {
            DashboardSkeleton.Content(
                windowWidthPx = rootWidth,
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
                visible = true,
                ready = capsuleReady,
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

            if (glintVisible) {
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
        dimJob?.cancel()
        if (rootWidth == 0 || !ValueAnimator.areAnimatorsEnabled()) {
            skeletonDim = target
            return
        }
        val from = skeletonDim
        dimJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(200L) { ms ->
                val t = (ms / 200f).coerceIn(0f, 1f)
                skeletonDim = from + (target - from) * t
            }
            dimJob = null
        }
    }

    private fun whenGathered(action: () -> Unit) {
        when (phase) {
            Phase.Gathered -> action()
            is Phase.Gathering -> phase = Phase.Gathering(afterGather = action)
            is Phase.AwaitingSplashExit -> phase = Phase.AwaitingSplashExit(afterGather = action)
            is Phase.AwaitingLayout -> phase = Phase.AwaitingLayout(afterGather = action)
            Phase.SplashHold -> gather(afterGather = action)
            Phase.Revealing, Phase.Disposed -> Unit
        }
    }

    /** Cross-fades the system icon to the same still portrait, then removes the system layer. */
    private fun fadeSystemSplash() {
        val active = splash ?: return
        if (active is SplashOverlay.Fading) return
        splashJob?.cancel()
        splashJob = null
        val provider = active.provider
        val icon = provider.iconView
        val released = {
            provider.remove()
            splash = null
            splashJob = null
            val awaiting = phase as? Phase.AwaitingSplashExit
            if (awaiting != null) gather(awaiting.afterGather)
        }
        portraitAlpha = 1f
        if (icon.width == 0 || !ValueAnimator.areAnimatorsEnabled()) {
            released()
            return
        }
        splash = SplashOverlay.Fading(provider)
        splashJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(100L) { ms ->
                icon.alpha = (1f - ms / 100f).coerceIn(0f, 1f)
            }
            released()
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
    private fun gather(afterGather: (() -> Unit)? = null) {
        phaseJob?.cancel()
        phaseJob = null
        if (!isBeforeGather) return
        if (splash != null) {
            phase = Phase.AwaitingSplashExit(afterGather)
            fadeSystemSplash()
            return
        }
        if (rootWidth <= 0 || rootHeight <= 0) {
            phase = Phase.AwaitingLayout(afterGather)
            return
        }
        if (!ValueAnimator.areAnimatorsEnabled()) {
            finishGather(afterGather)
            return
        }
        phase = Phase.Gathering(afterGather)
        capsuleReveal = 0f
        capsuleContentAlpha = 0f
        capsuleAlpha = 0f
        glintAlpha = 0f

        val baseX = rootWidth / 2f
        val baseY = rootHeight / 2f
        val start = PointF(baseX + portraitTx, baseY + portraitTy)
        val currentDensity = density
        val portraitPx = PORTRAIT_DP * currentDensity
        val glintPx = GLINT_DP * currentDensity
        val targetAvatarPx = if (avatarSizePx > 0) {
            avatarSizePx
        } else {
            (54f * currentDensity).roundToInt()
        }
        val scale = targetAvatarPx / portraitPx
        var surfaced = false
        var landed = false

        phaseJob = scope.launch(AndroidUiDispatcher.Main) {
            animateDuration(GATHER_MS.toLong()) { ms ->
                val end = expectedAvatarCenter()
                coverAlpha = 1f - STANDARD.transform(phase(ms, 0f, 320f))
                skeletonRevealedMs = ms
                val t = STANDARD.transform(phase(ms, 0f, LAND_MS))
                val x = (1f - t * t) * start.x + t * t * end.x
                val y = (1f - t) * (1f - t) * start.y + (1f - (1f - t) * (1f - t)) * end.y
                portraitTx = x - baseX
                portraitTy = y - baseY
                portraitScale = 1f + (scale - 1f) * t
                if (!surfaced && ms >= 160f) {
                    surfaced = true
                    onSurface()
                }
                if (!landed && ms >= LAND_MS) {
                    landed = true
                    portraitAlpha = 0f
                    capsuleAvatarAlpha = 1f
                }
                glintX = end.x + targetAvatarPx * (0.26f - 0.5f) - glintPx / 2f
                glintY = end.y + targetAvatarPx * (0.33f - 0.5f) - glintPx / 2f
                glintAlpha = (
                    phase(ms, LAND_MS - 20f, LAND_MS + 40f) -
                        phase(ms, LAND_MS + 40f, GATHER_MS)
                    ).coerceAtLeast(0f)
                capsuleAlpha = phase(ms, 200f, LAND_MS)
                capsuleReveal = STANDARD.transform(phase(ms, 240f, GATHER_MS))
                capsuleContentAlpha = phase(ms, LAND_MS, GATHER_MS)
            }
            val pending = (phase as? Phase.Gathering)?.afterGather
            phaseJob = null
            finishGather(pending)
        }
    }

    private fun finishGather(afterGather: (() -> Unit)?) {
        phase = Phase.Gathered
        coverVisible = false
        portraitVisible = false
        glintVisible = false
        glintAlpha = 0f
        skeletonRevealedMs = Float.POSITIVE_INFINITY
        capsuleReveal = 1f
        capsuleContentAlpha = 1f
        capsuleAlpha = 1f
        capsuleAvatarAlpha = 1f
        capsuleReady = true
        onSurface()
        if (afterGather != null) afterGather() else shimmering = true
    }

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
        val STANDARD = CubicBezierEasing(0.2f, 0f, 0f, 1f)
        val EMPHASIZED_DECELERATE = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)

        suspend fun animateDuration(durationMs: Long, onFrame: (ms: Float) -> Unit) {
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

        fun phase(value: Float, from: Float, to: Float): Float =
            ((value - from) / (to - from)).coerceIn(0f, 1f)
    }
}
