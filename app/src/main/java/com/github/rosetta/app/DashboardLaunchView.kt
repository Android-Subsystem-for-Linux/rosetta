package com.github.rosetta.app

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.PointF
import android.graphics.Rect
import android.os.SystemClock
import android.view.LayoutInflater
import android.view.View
import android.view.animation.LinearInterpolator
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreenViewProvider
import androidx.core.view.doOnLayout
import androidx.core.view.isVisible
import com.github.rosetta.app.databinding.LaunchScreenBinding
import kotlin.math.max

/**
 * Covers the dashboard from the system splash until its first page can take over. The portrait
 * gathers into a status capsule above a skeleton of the containers page, and the hand-off fades
 * the skeleton into the real page in place.
 */
@SuppressLint("ViewConstructor") // MainActivity constructs this view with its window callbacks.
internal class DashboardLaunchView(
    context: Context,
    fromSplash: Boolean,
    private val onSurface: () -> Unit,
    onRetry: () -> Unit,
) : FrameLayout(context) {
    private val views = LaunchScreenBinding.inflate(LayoutInflater.from(context), this)
    private val skeleton = views.launchSkeleton
    private val cover = views.launchCover
    private val portrait = views.launchPortrait
    private val glint = views.launchGlint
    private val capsule = views.launchCapsule
    private val slot = Rect()
    private val started = SystemClock.elapsedRealtime()
    private var stage = R.string.status_starting_engine
    private var hinge: Rect? = null
    private var iconOffsetX = 0f
    private var iconOffsetY = 0f
    private var splash: SplashScreenViewProvider? = null
    private var splashExit: ValueAnimator? = null
    private var gathered = !fromSplash
    private var gatherDue = false
    private var gathering: ValueAnimator? = null
    private var afterGather: (() -> Unit)? = null
    private var dimming: ValueAnimator? = null
    private var reveal: ValueAnimator? = null
    private var failedShown = false
    private val gatherWhenDue = Runnable { gather() }
    private val releaseSplash = Runnable { fadeSystemSplash() }

    init {
        isClickable = true
        capsule.onRetry(onRetry)
        if (gathered) {
            cover.isVisible = false
            portrait.isVisible = false
            capsule.avatarShown = true
            onSurface()
        } else {
            skeleton.revealed = 0f
            capsule.visibility = INVISIBLE
            capsule.avatarShown = false
        }
    }

    /** Starts, or after a failure restarts, preparing with [firstStage] in the capsule. */
    fun begin(firstStage: Int) {
        failedShown = false
        stage(firstStage)
        capsule.reset()
        dim(1f)
        if (gathered) {
            skeleton.shimmer(true)
        } else {
            val due = started + GATHER_DELAY - SystemClock.elapsedRealtime()
            postDelayed(gatherWhenDue, max(0, due))
        }
    }

    fun stage(label: Int) {
        stage = label
        val note = context.getString(R.string.status_image_hint)
            .takeIf { label == R.string.status_loading_image }
        capsule.show(context.getString(label), note)
    }

    fun progress(fraction: Float) = capsule.progress(fraction)

    fun failed(error: Throwable) {
        removeCallbacks(gatherWhenDue)
        failedShown = true
        whenGathered {
            skeleton.shimmer(false)
            dim(FAILED_DIM)
            capsule.fail(
                context.getString(R.string.status_failed_stage, context.getString(stage)),
                error.message ?: error.javaClass.name,
            )
        }
    }

    private fun dim(target: Float) {
        dimming?.cancel()
        if (!isLaidOut || !ValueAnimator.areAnimatorsEnabled()) {
            skeleton.dim = target
            return
        }
        dimming = ValueAnimator.ofFloat(skeleton.dim, target).apply {
            duration = 200
            addUpdateListener { skeleton.dim = it.animatedValue as Float }
            start()
        }
    }

    private fun whenGathered(action: () -> Unit) {
        if (gathered && gathering == null) return action()
        afterGather = action
        gather()
    }

    fun takeSystemSplash(provider: SplashScreenViewProvider) {
        if (!isAttachedToWindow || gathered || reveal != null) {
            provider.remove()
            return
        }
        val icon = provider.iconView
        if (icon.width > 0 && icon.height > 0) {
            val point = IntArray(2)
            val root = IntArray(2)
            icon.getLocationInWindow(point)
            getLocationInWindow(root)
            iconOffsetX = point[0] - root[0] + (icon.width - width) / 2f
            iconOffsetY = point[1] - root[1] + (icon.height - height) / 2f
            // The platform surface can be the 192dp mask. The PNG includes the full 288dp canvas.
            requestLayout()
        }
        splash = provider
        portrait.alpha = 0f
        provider.view.setBackgroundColor(Color.TRANSPARENT)
        val end = provider.iconAnimationStartMillis + provider.iconAnimationDurationMillis
        val delay = (end - System.currentTimeMillis()).coerceAtLeast(0)
        if (failedShown || delay == 0L || !ValueAnimator.areAnimatorsEnabled()) {
            fadeSystemSplash()
        } else {
            postDelayed(releaseSplash, delay)
        }
    }

    /** Cross-fades the system icon to the same still portrait, then removes the system layer. */
    private fun fadeSystemSplash() {
        removeCallbacks(releaseSplash)
        val provider = splash ?: return
        if (splashExit != null) return
        val icon = provider.iconView
        val released = {
            provider.remove()
            splash = null
            splashExit = null
            if (gatherDue) gather()
        }
        portrait.alpha = 1f
        if (icon.width == 0 || !ValueAnimator.areAnimatorsEnabled()) return released()
        splashExit = ObjectAnimator.ofFloat(icon, View.ALPHA, 1f, 0f).apply {
            duration = 100
            interpolator = LinearInterpolator()
            doOnEnd { released() }
            start()
        }
    }

    /**
     * The portrait drops into the capsule's avatar along an arc while the pink cover clears and
     * the skeleton rows rise. A system icon still on screen is released first; it cannot move.
     */
    private fun gather() {
        removeCallbacks(gatherWhenDue)
        if (gathered) return
        if (splash != null) {
            gatherDue = true
            fadeSystemSplash()
            return
        }
        if (!isLaidOut) return doOnLayout { gather() }
        gathered = true
        gatherDue = false
        capsule.visibility = VISIBLE
        if (!ValueAnimator.areAnimatorsEnabled()) return finishGather()
        capsule.reveal = 0f
        capsule.contentAlpha = 0f
        capsule.alpha = 0f
        val baseX = portrait.left + portrait.width / 2f
        val baseY = portrait.top + portrait.height / 2f
        val start = PointF(baseX + portrait.translationX, baseY + portrait.translationY)
        val end = capsule.avatarCenter()
        val scale = capsule.avatarSize / portrait.width.toFloat()
        placeGlint(end)
        var surfaced = false
        gathering = ValueAnimator.ofFloat(0f, GATHER_MS).apply {
            duration = GATHER_MS.toLong()
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                cover.alpha = 1 - STANDARD.getInterpolation(phase(ms, 0f, 320f))
                skeleton.revealed = ms
                // A quadratic arc with its control point below the start: it falls, then slides.
                val t = STANDARD.getInterpolation(phase(ms, 0f, LAND_MS))
                val x = (1 - t * t) * start.x + t * t * end.x
                val y = (1 - t) * (1 - t) * start.y + (1 - (1 - t) * (1 - t)) * end.y
                portrait.translationX = x - baseX
                portrait.translationY = y - baseY
                portrait.scaleX = 1 + (scale - 1) * t
                portrait.scaleY = portrait.scaleX
                if (!surfaced && ms >= 160f) {
                    surfaced = true
                    onSurface()
                }
                if (ms >= LAND_MS && portrait.isVisible) {
                    portrait.isVisible = false
                    capsule.avatarShown = true
                }
                glint.alpha = phase(ms, LAND_MS - 20f, LAND_MS + 40f) -
                    phase(ms, LAND_MS + 40f, GATHER_MS)
                // The capsule's circle appears under the portrait as it comes in to land.
                capsule.alpha = phase(ms, 200f, LAND_MS)
                capsule.reveal = STANDARD.getInterpolation(phase(ms, 240f, GATHER_MS))
                capsule.contentAlpha = phase(ms, LAND_MS, GATHER_MS)
            }
            doOnEnd {
                gathering = null
                finishGather()
            }
            start()
        }
    }

    private fun finishGather() {
        cover.isVisible = false
        portrait.isVisible = false
        glint.alpha = 0f
        skeleton.revealed = Float.POSITIVE_INFINITY
        capsule.reveal = 1f
        capsule.contentAlpha = 1f
        capsule.alpha = 1f
        capsule.avatarShown = true
        onSurface()
        val next = afterGather
        afterGather = null
        if (next != null) next() else skeleton.shimmer(true)
    }

    /** The glint sits on the avatar's key pupil, at (26 %, 33 %) of the portrait canvas. */
    private fun placeGlint(avatar: PointF) {
        val size = capsule.avatarSize
        glint.scaleX = .5f
        glint.scaleY = .5f
        glint.x = avatar.x + size * (.26f - .5f) - glint.width / 2f
        glint.y = avatar.y + size * (.33f - .5f) - glint.height / 2f
    }

    fun setSafeArea(insets: Insets, separatingHinge: Rect?) {
        hinge = separatingHinge
        skeleton.setSafeArea(insets, separatingHinge)
        requestLayout()
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val height = MeasureSpec.getSize(heightMeasureSpec)
        skeleton.capsuleSlot(MeasureSpec.getSize(widthMeasureSpec), height, slot)
        val params = capsule.layoutParams as LayoutParams
        params.width = slot.width()
        params.leftMargin = slot.left
        params.bottomMargin = height - slot.bottom
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        if (gathered) return
        val fold = hinge
        val artRight = fold?.takeIf { it.height() > it.width() }?.left ?: width
        val artBottom = fold?.takeIf { it.width() >= it.height() }?.top ?: height
        portrait.translationX = (artRight - width) / 2f + iconOffsetX
        portrait.translationY = (artBottom - height) / 2f + iconOffsetY
    }

    /**
     * Hands over to the measured first page. On a compact portrait page whose h1 matches the
     * skeleton title, the title docks onto it and the capsule settles onto the bottom navigation
     * as the cover fades. Other layouts, prompts and pages ready before the gather fade through.
     */
    fun handOff(frame: DashboardBridge.Frame, onBars: () -> Unit, done: () -> Unit) {
        removeCallbacks(gatherWhenDue)
        if (gathering != null) {
            afterGather = { handOff(frame, onBars, done) }
            return
        }
        fadeSystemSplash()
        skeleton.shimmer(false)
        if (!ValueAnimator.areAnimatorsEnabled()) {
            onBars()
            done()
            return
        }
        val titleTop = frame.titleTop
        val nav = frame.nav
        val docked = gathered && !frame.reduceMotion && frame.compact && hinge == null &&
            width < height && frame.title == skeleton.title && titleTop != null && nav != null
        val duration = when {
            frame.reduceMotion -> 80L
            docked -> DOCK_MS
            else -> FADE_MS
        }
        var switchedBars = false
        reveal = ValueAnimator.ofFloat(0f, duration.toFloat()).apply {
            this.duration = duration
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                when {
                    docked -> {
                        val settle = STANDARD.getInterpolation(phase(ms, 0f, 120f))
                        skeleton.titleShift = (titleTop - skeleton.titleTop) * settle
                        capsule.morph(nav, frame.navRadius, settle)
                        capsule.contentAlpha = 1 - phase(ms, 0f, 100f)
                        capsule.avatarShown = ms < 100f
                        alpha = 1 - phase(ms, 60f, 260f)
                    }

                    frame.reduceMotion -> alpha = 1 - it.animatedFraction

                    else -> {
                        alpha = 1 - phase(it.animatedFraction, 0f, .7f)
                        if (!gathered) {
                            val settle = EMPHASIZED_DECELERATE.getInterpolation(it.animatedFraction)
                            portrait.scaleX = 1 + .06f * settle
                            portrait.scaleY = portrait.scaleX
                        }
                    }
                }
                if (!switchedBars && alpha < .5f) {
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

    private fun phase(value: Float, from: Float, to: Float) =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    override fun onDetachedFromWindow() {
        removeCallbacks(gatherWhenDue)
        removeCallbacks(releaseSplash)
        for (animator in listOf(gathering, reveal, dimming, splashExit)) {
            animator?.removeAllListeners()
            animator?.cancel()
        }
        splash?.remove()
        splash = null
        super.onDetachedFromWindow()
    }

    private companion object {
        const val GATHER_DELAY = 900L
        const val GATHER_MS = 480f
        const val LAND_MS = 360f
        const val DOCK_MS = 320L
        const val FADE_MS = 260L
        const val FAILED_DIM = .4f

        // Material 3 easing: standard for the gather and the dock, emphasized decelerate for the
        // small scale of the fade-through.
        val STANDARD = PathInterpolator(.2f, 0f, 0f, 1f)
        val EMPHASIZED_DECELERATE = PathInterpolator(.05f, .7f, .1f, 1f)
    }
}
