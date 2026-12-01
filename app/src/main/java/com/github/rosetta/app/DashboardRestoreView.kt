package com.github.rosetta.app

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.view.Gravity
import android.view.animation.LinearInterpolator
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.view.doOnLayout
import androidx.core.view.isVisible
import kotlin.math.roundToInt

/**
 * Covers the page while it comes back from the background. The picture taken when the app left
 * continues the system's task snapshot. A page that has not painted again after [STATUS_DELAY] ms
 * gets the status capsule, which rises out of the bottom navigation and settles back onto it once
 * the page paints.
 */
@SuppressLint("ViewConstructor") // MainActivity constructs this view with the page's picture.
internal class DashboardRestoreView(
    context: Context,
    private val picture: Bitmap?,
    private val page: DashboardBridge.Frame,
) : FrameLayout(context) {
    private val capsule = DashboardStatusCapsule(context, null)
    private val pagePaint = Paint().apply { color = context.getColor(R.color.dashboard_page) }
    private var insets = Insets.NONE
    private var scrim = 0f
    private var entering: ValueAnimator? = null
    private var afterEnter: (() -> Unit)? = null
    private var leaving: ValueAnimator? = null
    private val showStatus = Runnable { enter() }

    init {
        isClickable = true
        setWillNotDraw(false)
        capsule.visibility = INVISIBLE
        capsule.show(context.getString(R.string.status_restoring_page), null)
        val wrap = LayoutParams.WRAP_CONTENT
        addView(capsule, LayoutParams(wrap, wrap, Gravity.BOTTOM or Gravity.START))
        postDelayed(showStatus, STATUS_DELAY)
    }

    fun setSafeArea(insets: Insets) {
        this.insets = insets
        requestLayout()
    }

    /** The bottom navigation in this view, where the page was measured at the same size. */
    private fun navigation(): RectF? = page.nav?.takeIf {
        page.compact && !it.isEmpty && page.viewWidth == width && page.viewHeight == height
    }

    /** The page is taking a while: the navigation turns into the capsule over the dimmed picture. */
    private fun enter() {
        if (!isLaidOut) return doOnLayout { enter() }
        capsule.visibility = VISIBLE
        if (!ValueAnimator.areAnimatorsEnabled()) {
            scrim = SCRIM
            invalidate()
            return
        }
        val nav = navigation()?.takeIf { !page.reduceMotion }
        entering = ValueAnimator.ofFloat(0f, ENTER_MS).apply {
            duration = ENTER_MS.toLong()
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                scrim = SCRIM * phase(ms, 0f, 200f)
                invalidate()
                val settle = STANDARD.getInterpolation(phase(ms, 0f, ENTER_MS))
                if (nav != null) {
                    capsule.alpha = phase(ms, 0f, 80f)
                    capsule.morph(nav, page.navRadius, 1 - settle)
                } else {
                    capsule.alpha = phase(ms, 0f, 120f)
                    if (!page.reduceMotion) capsule.reveal = settle
                }
                capsule.contentAlpha = phase(ms, 120f, ENTER_MS)
                capsule.avatarAlpha = capsule.contentAlpha
            }
            doOnEnd {
                entering = null
                val next = afterEnter
                afterEnter = null
                next?.invoke()
            }
            start()
        }
    }

    /** The page painted: the capsule settles back onto the navigation and the cover fades. */
    fun reveal(done: () -> Unit) {
        removeCallbacks(showStatus)
        if (leaving != null) return
        if (entering != null) {
            afterEnter = { reveal(done) }
            return
        }
        val status = capsule.isVisible
        val nav = navigation()?.takeIf { status && !page.reduceMotion }
        val duration = when {
            page.reduceMotion -> 80L
            nav != null -> DOCK_MS
            status -> FADE_MS
            else -> PICTURE_FADE_MS
        }
        leave(duration, done) { ms ->
            if (nav == null) {
                alpha = 1 - ms / duration
            } else {
                capsule.morph(nav, page.navRadius, STANDARD.getInterpolation(phase(ms, 0f, 120f)))
                capsule.contentAlpha = 1 - phase(ms, 0f, 100f)
                capsule.avatarAlpha = capsule.contentAlpha
                alpha = 1 - phase(ms, 60f, 260f)
            }
        }
    }

    /** Fades out over the failure screen that takes its place. */
    fun dismiss(done: () -> Unit) {
        removeCallbacks(showStatus)
        afterEnter = null
        if (leaving != null) return
        leave(FADE_MS, done) { ms -> alpha = 1 - ms / FADE_MS }
    }

    private fun leave(duration: Long, done: () -> Unit, update: (ms: Float) -> Unit) {
        if (!ValueAnimator.areAnimatorsEnabled()) return done()
        leaving = ValueAnimator.ofFloat(0f, duration.toFloat()).apply {
            this.duration = duration
            interpolator = LinearInterpolator()
            addUpdateListener { update(it.animatedValue as Float) }
            doOnEnd { done() }
            start()
        }
    }

    private fun phase(value: Float, from: Float, to: Float) =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        capsule.place(
            MeasureSpec.getSize(widthMeasureSpec),
            MeasureSpec.getSize(heightMeasureSpec),
            insets,
        )
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    /** A picture taken at another window size would not line up; the page color stands in. */
    override fun onDraw(canvas: Canvas) {
        val shown = picture?.takeIf { it.width == width && it.height == height }
        pagePaint.alpha = if (shown == null) 255 else (255 * scrim).roundToInt()
        shown?.let { canvas.drawBitmap(it, 0f, 0f, null) }
        canvas.drawPaint(pagePaint)
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(showStatus)
        for (animator in listOf(entering, leaving)) {
            animator?.removeAllListeners()
            animator?.cancel()
        }
        super.onDetachedFromWindow()
    }

    private companion object {
        const val STATUS_DELAY = 300L
        const val ENTER_MS = 240f
        const val DOCK_MS = 320L
        const val FADE_MS = 260L
        const val PICTURE_FADE_MS = 120L

        /** Page color over the picture while the capsule shows: the page is not live yet. */
        const val SCRIM = .12f
        val STANDARD = PathInterpolator(.2f, 0f, 0f, 1f)
    }
}
