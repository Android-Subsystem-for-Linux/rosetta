package com.github.rosetta.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.PorterDuff
import android.graphics.PorterDuffXfermode
import android.graphics.Rect
import android.graphics.Shader
import android.util.AttributeSet
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.view.animation.DecelerateInterpolator
import android.view.animation.LinearInterpolator
import android.widget.FrameLayout
import androidx.core.graphics.Insets
import androidx.core.view.children
import com.github.rosetta.app.databinding.LaunchSkeletonBinding
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The containers page before it exists, laid out by `layout/launch_skeleton` like the web UI's
 * compact or expanded shell, so the launch screen can hand over to the real page in place.
 */
internal class DashboardSkeletonView(context: Context, attrs: AttributeSet?) :
    FrameLayout(context, attrs) {
    private val views = LaunchSkeletonBinding.inflate(LayoutInflater.from(context), this, true)
    private val content = views.root
    private val heading = views.skeletonTitle
    private val expanded = resources.getBoolean(R.bool.skeleton_expanded)
    private val bands = mutableListOf<View>().also { collectBands(content, it) }
    private val rise = resources.displayMetrics.density * 4
    private val glow = Paint().apply { xfermode = PorterDuffXfermode(PorterDuff.Mode.SRC_ATOP) }
    private val glowMatrix = Matrix()
    private val shimmer = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 1_600
        repeatCount = ValueAnimator.INFINITE
        interpolator = LinearInterpolator()
        addUpdateListener { invalidate() }
    }
    private var shimmering = false
    private var insets = Insets.NONE
    private var hinge: Rect? = null

    init {
        setBackgroundResource(R.color.dashboard_page)
    }

    val title: String = heading.text.toString()

    /** Top of the page title's line box in this view, in px. */
    val titleTop: Float
        get() {
            var top = heading.top.toFloat()
            var parent = heading.parent as View
            while (parent !== this) {
                top += parent.top
                parent = parent.parent as View
            }
            return top
        }

    /** Vertical offset of the title only, for docking it onto the real h1. */
    var titleShift: Float
        get() = heading.translationY
        set(value) {
            heading.translationY = value
        }

    /** Milliseconds into the reveal; each band rises [BAND_DELAY] ms after the one above. */
    var revealed = Float.POSITIVE_INFINITY
        set(value) {
            field = value
            bands.forEachIndexed { i, band ->
                val shown = RISE.getInterpolation(
                    ((value - i * BAND_DELAY) / BAND_RISE).coerceIn(0f, 1f),
                )
                band.alpha = shown
                band.translationY = (1 - shown) * rise
            }
        }

    /** Opacity of the placeholders; a failure dims them behind the error card. */
    var dim: Float
        get() = content.alpha
        set(value) {
            content.alpha = value
        }

    private fun collectBands(view: View, out: MutableList<View>) {
        if (view.tag == BAND) {
            out += view
        } else if (view is ViewGroup) {
            view.children.forEach { collectBands(it, out) }
        }
    }

    fun setSafeArea(bars: Insets, separatingHinge: Rect?) {
        insets = bars
        hinge = separatingHinge
        setPadding(bars.left, bars.top, bars.right, bars.bottom)
        invalidate()
    }

    fun shimmer(on: Boolean) {
        shimmering = on
        if (on && isAttachedToWindow && ValueAnimator.areAnimatorsEnabled()) {
            if (!shimmer.isStarted) shimmer.start()
        } else {
            shimmer.cancel()
        }
        invalidate()
    }

    /**
     * Where the status capsule sits in a window of [width] x [height] px: on the bottom
     * navigation's place in the compact shell, over the main panel above the engine status bar
     * in the expanded one. Only left, right and bottom are set.
     */
    fun capsuleSlot(width: Int, height: Int, out: Rect) {
        val res = resources
        if (!expanded) {
            val w = min(
                width * .98f,
                res.getDimension(R.dimen.launch_capsule_max_width),
            ).roundToInt()
            val margin =
                max(res.getDimensionPixelSize(R.dimen.launch_capsule_margin), insets.bottom)
            out.set((width - w) / 2, 0, (width + w) / 2, height - margin)
            return
        }
        val gap = res.getDimensionPixelSize(R.dimen.skeleton_shell_gap)
        val left = insets.left + res.getDimensionPixelSize(R.dimen.skeleton_sidebar_width)
        val right = width - insets.right - gap
        val bottom =
            height - insets.bottom - res.getDimensionPixelSize(R.dimen.skeleton_status_bar_height) -
                gap
        val margin = res.getDimensionPixelSize(R.dimen.launch_capsule_margin)
        val w = min(
            res.getDimensionPixelSize(R.dimen.launch_capsule_panel_width),
            right - left - margin * 2,
        )
        val center = (left + right) / 2
        out.set(center - w / 2, 0, center + w / 2, bottom - margin)
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        val band = w * .6f
        val ink = context.getColor(R.color.skeleton_bar)
        glow.shader = LinearGradient(
            0f,
            0f,
            band,
            0f,
            intArrayOf(0, ink, 0),
            floatArrayOf(0f, .5f, 1f),
            Shader.TileMode.CLAMP,
        )
    }

    /** A separating hinge cuts the page; the highlight sweeps over the placeholders only. */
    override fun dispatchDraw(canvas: Canvas) {
        hinge?.let { canvas.clipOutRect(it) }
        if (!shimmer.isRunning) return super.dispatchDraw(canvas)
        val layer = canvas.saveLayer(0f, 0f, width.toFloat(), height.toFloat(), null)
        super.dispatchDraw(canvas)
        val band = width * .6f
        glowMatrix.setRotate(20f)
        glowMatrix.postTranslate(-band + (width + band * 2) * (shimmer.animatedValue as Float), 0f)
        glow.shader.setLocalMatrix(glowMatrix)
        glow.alpha = (255 * dim).roundToInt()
        canvas.drawRect(0f, 0f, width.toFloat(), height.toFloat(), glow)
        canvas.restoreToCount(layer)
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (shimmering) shimmer(true)
    }

    override fun onDetachedFromWindow() {
        shimmer.cancel()
        super.onDetachedFromWindow()
    }

    private companion object {
        const val BAND = "band"
        const val BAND_DELAY = 24f
        const val BAND_RISE = 200f
        val RISE = DecelerateInterpolator(1.6f)
    }
}
