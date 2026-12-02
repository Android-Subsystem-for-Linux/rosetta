package com.github.rosetta.app

import android.animation.ValueAnimator
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Canvas
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.PointF
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.util.AttributeSet
import android.view.LayoutInflater
import android.view.View
import android.view.ViewOutlineProvider
import android.view.animation.AccelerateDecelerateInterpolator
import android.view.animation.LinearInterpolator
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.Toast
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.view.isVisible
import com.github.rosetta.app.databinding.LaunchCapsuleBinding
import java.text.NumberFormat
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** The launch and restore status: the stage and its progress, then after a failure the cause and retry. */
internal class DashboardStatusCapsule(context: Context, attrs: AttributeSet?) :
    LinearLayout(context, attrs) {
    private val density = resources.displayMetrics.density
    private val expanded = resources.getBoolean(R.bool.skeleton_expanded)
    private val shape = GradientDrawable().apply {
        setColor(context.getColor(R.color.dashboard_card))
        setStroke(density.roundToInt(), context.getColor(R.color.dashboard_border))
    }
    private val progressPaint = Paint().apply {
        color = context.getColor(R.color.dashboard_primary)
    }
    private val sweep = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 1_400
        repeatCount = ValueAnimator.INFINITE
        interpolator = AccelerateDecelerateInterpolator()
        addUpdateListener { invalidate() }
    }
    private val percentFormat = NumberFormat.getPercentInstance()
    private val views = LaunchCapsuleBinding.inflate(LayoutInflater.from(context), this)
    private var fraction: Float? = null
    private var busy = true
    private var announced = -1
    private var resizing: ValueAnimator? = null
    private var animatedHeight: Int? = null
    private var pendingResize: ((targetHeight: Int) -> Unit)? = null
    private var hintAlpha = 1f
    private var collapsing: View? = null
    private var morphFrom: Rect? = null
    private var morphRadius = 0f

    /** Share of the capsule shown, growing out from the avatar circle while the launch screen gathers. */
    var reveal = 1f
        set(value) {
            field = value
            invalidateOutline()
        }

    /** Opacity of the text and progress line; the avatar is handed over separately. */
    var contentAlpha = 1f
        set(value) {
            field = value
            with(views) {
                capsuleStatus.alpha = value
                capsulePercent.alpha = value
                capsuleHint.alpha = value * hintAlpha
                capsuleFailure.alpha = value
            }
            invalidate()
        }

    var avatarAlpha: Float
        get() = views.capsuleAvatar.alpha
        set(value) {
            views.capsuleAvatar.alpha = value
        }

    private var radius = ROW_HEIGHT_DP / 2 * density
        set(value) {
            field = value
            shape.cornerRadius = value
            invalidateOutline()
        }

    init {
        orientation = VERTICAL
        shape.cornerRadius = radius
        background = shape
        elevation = 6 * density
        setWillNotDraw(false)
        clipToOutline = true
        outlineProvider = object : ViewOutlineProvider() {
            override fun getOutline(view: View, outline: Outline) {
                val circle = views.capsuleRow.height.toFloat()
                val shownWidth = circle + (width - circle) * reveal
                val shownHeight = circle + (height - circle) * reveal
                outline.setRoundRect(
                    0,
                    0,
                    shownWidth.roundToInt(),
                    shownHeight.roundToInt(),
                    min(radius, shownHeight / 2f),
                )
            }
        }
        views.capsuleCopy.setOnClickListener { copyDetails() }
    }

    fun onRetry(action: () -> Unit) = views.capsuleRetry.setOnClickListener { action() }

    /**
     * Places the capsule in a full-window frame of [width] x [height] px: on the bottom
     * navigation's place in the compact shell, over the main panel above the engine status bar
     * in the expanded one.
     */
    fun place(width: Int, height: Int, insets: Insets) {
        val params = layoutParams as FrameLayout.LayoutParams
        val margin = resources.getDimensionPixelSize(R.dimen.launch_capsule_margin)
        if (!expanded) {
            params.width =
                min(width * .98f, resources.getDimension(R.dimen.launch_capsule_max_width))
                    .roundToInt()
            params.leftMargin = (width - params.width) / 2
            params.bottomMargin = max(margin, insets.bottom)
            return
        }
        val gap = resources.getDimensionPixelSize(R.dimen.skeleton_shell_gap)
        val left = insets.left + resources.getDimensionPixelSize(R.dimen.skeleton_sidebar_width)
        val right = width - insets.right - gap
        params.width = min(
            resources.getDimensionPixelSize(R.dimen.launch_capsule_panel_width),
            right - left - margin * 2,
        )
        params.leftMargin = (left + right) / 2 - params.width / 2
        params.bottomMargin = insets.bottom +
            resources.getDimensionPixelSize(R.dimen.skeleton_status_bar_height) + gap + margin
    }

    /** Center of the avatar in the parent's coordinates, where the gathering portrait lands. */
    fun avatarCenter(): PointF {
        val row = views.capsuleRow
        val avatar = views.capsuleAvatar
        return PointF(
            left + row.left + avatar.left + avatar.width / 2f,
            top + row.top + avatar.top + avatar.height / 2f,
        )
    }

    val avatarSize: Int
        get() = views.capsuleAvatar.width

    fun show(label: String, note: String?) {
        val animateText = isShown && contentAlpha >= 1f && ValueAnimator.areAnimatorsEnabled()
        updateHint(note)
        hidePercent(animateText)
        val status = views.capsuleStatus
        status.contentDescription = null
        fraction = null
        announced = -1
        if (status.text == label) return
        if (!animateText) {
            status.animate().cancel()
            status.alpha = contentAlpha
            status.text = label
            return
        }
        status.animate().cancel()
        status.animate().alpha(0f).setDuration(TEXT_FADE_MS).withEndAction {
            status.text = label
            status.animate().alpha(contentAlpha).setDuration(TEXT_FADE_MS).start()
        }.start()
    }

    fun progress(value: Float) = with(views) {
        fraction = value
        capsulePercent.animate().cancel()
        capsulePercent.alpha = contentAlpha
        capsulePercent.isVisible = true
        capsulePercent.text = percentFormat.format(value)
        // The live region speaks every tenth, not every percent.
        val tenth = (value * 10).toInt()
        if (tenth != announced) {
            announced = tenth
            capsuleStatus.contentDescription = context.getString(
                R.string.status_image_progress,
                capsuleStatus.text,
                capsulePercent.text,
            )
        }
        invalidate()
    }

    fun fail(stageText: String, detail: String) = with(views) {
        val wasAnimating = animatedHeight != null
        val fromHeight = height
        cancelResize()
        busy = false
        sweep.cancel()
        fraction = null
        capsulePercent.animate().cancel()
        capsulePercent.alpha = contentAlpha
        capsulePercent.isVisible = false
        capsuleHint.isVisible = false
        capsuleHint.text = null
        hintAlpha = 1f
        capsuleHint.alpha = contentAlpha
        capsuleStatus.animate().cancel()
        capsuleStatus.alpha = contentAlpha
        capsuleStatus.contentDescription = null
        capsuleStatus.setText(R.string.status_startup_failed)
        capsuleStage.text = stageText
        capsuleDetails.text = detail
        capsuleDetails.scrollTo(0, 0)
        capsuleFailure.isVisible = true
        if (canAnimateResize()) {
            resizeToMeasured(fromHeight)
        } else if (wasAnimating) {
            requestLayout()
        }
    }

    fun reset() {
        busy = true
        if (isAttachedToWindow) runSweep()
        if (views.capsuleFailure.isVisible && collapsing !== views.capsuleFailure) {
            collapse(views.capsuleFailure)
        }
    }

    private fun hidePercent(animate: Boolean) {
        val percent = views.capsulePercent
        percent.animate().cancel()
        if (!percent.isVisible) return
        if (!animate) {
            percent.isVisible = false
            percent.alpha = contentAlpha
            return
        }
        percent.animate().alpha(0f).setDuration(TEXT_FADE_MS).withEndAction {
            percent.isVisible = false
            percent.alpha = contentAlpha
        }.start()
    }

    private fun updateHint(note: String?) {
        val hint = views.capsuleHint
        if (note != null) {
            if (hint.isVisible && collapsing !== hint && hint.text == note) return
            val wasAnimating = animatedHeight != null
            val wasCollapsingFailure = collapsing === views.capsuleFailure
            val fromHeight = height
            val fromAlpha = if (hint.isVisible) hintAlpha else 0f
            cancelResize()
            if (wasCollapsingFailure) views.capsuleFailure.isVisible = false
            hint.text = note
            hint.isVisible = true
            if (!canAnimateResize()) {
                hintAlpha = 1f
                hint.alpha = contentAlpha
                if (wasAnimating) requestLayout()
                return
            }
            hintAlpha = fromAlpha
            hint.alpha = contentAlpha * fromAlpha
            resizeToMeasured(fromHeight) { progress ->
                hintAlpha = lerp(fromAlpha, 1f, phase(progress, HINT_IN_START, 1f))
                hint.alpha = contentAlpha * hintAlpha
            }
            return
        }
        if (!hint.isVisible || collapsing === hint) return
        val fromAlpha = hintAlpha
        collapse(
            hint,
            onProgress = { progress ->
                hintAlpha = fromAlpha * (1f - phase(progress, 0f, HINT_OUT_END))
                hint.alpha = contentAlpha * hintAlpha
            },
            onEnd = {
                hintAlpha = 1f
                hint.alpha = contentAlpha
                hint.text = null
            },
        )
    }

    private fun collapse(child: View, onProgress: (Float) -> Unit = {}, onEnd: () -> Unit = {}) {
        val finish = {
            collapsing = null
            child.isVisible = false
            onEnd()
        }
        if (!canAnimateResize() || height == collapsedHeight()) {
            cancelResize()
            return finish()
        }
        val fromHeight = height
        cancelResize()
        collapsing = child
        resize(from = fromHeight, to = ::collapsedHeight, onProgress = onProgress, onEnd = finish)
    }

    private fun canAnimateResize(): Boolean =
        isShown && isLaidOut && ValueAnimator.areAnimatorsEnabled()

    /** Keeps the current visual height through the layout pass, then animates to the new height. */
    private fun resizeToMeasured(fromHeight: Int, onProgress: (Float) -> Unit = {}) {
        animatedHeight = fromHeight
        pendingResize = { targetHeight ->
            if (fromHeight == targetHeight) {
                animatedHeight = null
                onProgress(1f)
            } else {
                resize(fromHeight, { measuredHeight }, onProgress = onProgress)
            }
        }
        requestLayout()
    }

    /** Animates height from the fixed bottom edge; the top row rides on the top edge. */
    private fun resize(
        from: Int,
        to: () -> Int,
        onProgress: (Float) -> Unit = {},
        onEnd: () -> Unit = {},
    ) {
        animatedHeight = from
        top = bottom - from
        invalidateOutline()
        resizing = ValueAnimator.ofFloat(0f, 1f).apply {
            duration = RESIZE_MS
            interpolator = LinearInterpolator()
            addUpdateListener {
                val progress = it.animatedValue as Float
                val current =
                    lerp(from.toFloat(), to().toFloat(), STANDARD.getInterpolation(progress))
                        .roundToInt()
                animatedHeight = current
                top = bottom - current
                invalidateOutline()
                onProgress(progress)
            }
            doOnEnd {
                resizing = null
                animatedHeight = null
                top = bottom - to()
                invalidateOutline()
                onEnd()
            }
            start()
        }
    }

    private fun cancelResize() {
        pendingResize = null
        collapsing = null
        resizing?.apply {
            removeAllListeners()
            cancel()
        }
        resizing = null
        animatedHeight = null
    }

    private fun collapsedHeight(): Int = views.capsuleRow.bottom + paddingBottom

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        super.onLayout(changed, l, t, r, b)
        val pending = pendingResize
        if (pending != null) {
            pendingResize = null
            pending(b - t)
            return
        }
        // Hold the animated height if child text or visibility changes trigger a relayout mid-flight.
        animatedHeight?.let { current ->
            top = b - current
            invalidateOutline()
        }
    }

    /** Moves the capsule onto the page's bottom navigation during the hand-off. */
    fun morph(target: RectF, targetRadius: Float, progress: Float) {
        val from = morphFrom ?: run {
            cancelResize()
            Rect(left, top, right, bottom).also {
                morphFrom = it
                morphRadius = radius
            }
        }
        left = lerp(from.left.toFloat(), target.left, progress).roundToInt()
        top = lerp(from.top.toFloat(), target.top, progress).roundToInt()
        right = lerp(from.right.toFloat(), target.right, progress).roundToInt()
        bottom = lerp(from.bottom.toFloat(), target.bottom, progress).roundToInt()
        radius = lerp(morphRadius, targetRadius, progress)
    }

    private fun lerp(from: Float, to: Float, t: Float) = from + (to - from) * t

    private fun phase(value: Float, from: Float, to: Float) =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    private fun copyDetails() {
        val text = "${views.capsuleStage.text}\n${views.capsuleDetails.text}"
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText(views.capsuleStatus.text, text))
        // Android 13 and later confirm clipboard writes themselves.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            Toast.makeText(context, R.string.details_copied, Toast.LENGTH_SHORT).show()
        }
    }

    override fun dispatchDraw(canvas: Canvas) {
        super.dispatchDraw(canvas)
        if (!busy) return
        val line = 2.5f * density
        progressPaint.alpha = (255 * contentAlpha).roundToInt()
        val share = fraction
        if (share != null) {
            canvas.drawRect(0f, height - line, width * share, height.toFloat(), progressPaint)
        } else if (sweep.isRunning) {
            val segment = width * .32f
            val x = -segment + (width + segment) * (sweep.animatedValue as Float)
            canvas.drawRect(x, height - line, x + segment, height.toFloat(), progressPaint)
        }
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (busy) runSweep()
    }

    override fun onDetachedFromWindow() {
        sweep.cancel()
        cancelResize()
        views.capsuleStatus.animate().cancel()
        views.capsulePercent.animate().cancel()
        super.onDetachedFromWindow()
    }

    private fun runSweep() {
        if (ValueAnimator.areAnimatorsEnabled() && !sweep.isStarted) sweep.start()
    }

    private companion object {
        const val ROW_HEIGHT_DP = 56f
        const val TEXT_FADE_MS = 60L
        const val RESIZE_MS = 240L
        const val HINT_IN_START = .25f
        const val HINT_OUT_END = .4f
        val STANDARD = PathInterpolator(.2f, 0f, 0f, 1f)
    }
}
