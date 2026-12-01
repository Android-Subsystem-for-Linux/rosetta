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
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.Toast
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.view.doOnNextLayout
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
    private var morphFrom: Rect? = null
    private var morphRadius = 0f

    /** Share of the width shown, growing out from the avatar while the launch screen gathers. */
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
                for (view in listOf(capsuleStatus, capsulePercent, capsuleHint, capsuleFailure)) {
                    view.alpha = value
                }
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
                val shown = circle + (width - circle) * reveal
                outline.setRoundRect(0, 0, shown.roundToInt(), height, min(radius, height / 2f))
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
        views.capsuleHint.text = note
        views.capsuleHint.isVisible = note != null
        views.capsulePercent.isVisible = false
        val status = views.capsuleStatus
        status.contentDescription = null
        fraction = null
        announced = -1
        if (status.text == label) return
        if (!isShown || contentAlpha < 1f || !ValueAnimator.areAnimatorsEnabled()) {
            status.text = label
            return
        }
        status.animate().cancel()
        status.animate().alpha(0f).setDuration(60).withEndAction {
            status.text = label
            status.animate().alpha(contentAlpha).setDuration(60).start()
        }.start()
    }

    fun progress(value: Float) = with(views) {
        fraction = value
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
        busy = false
        sweep.cancel()
        fraction = null
        capsulePercent.isVisible = false
        capsuleHint.isVisible = false
        capsuleStatus.animate().cancel()
        capsuleStatus.alpha = contentAlpha
        capsuleStatus.contentDescription = null
        capsuleStatus.setText(R.string.status_startup_failed)
        capsuleStage.text = stageText
        capsuleDetails.text = detail
        capsuleDetails.scrollTo(0, 0)
        expand()
    }

    fun reset() {
        busy = true
        if (isAttachedToWindow) runSweep()
        if (views.capsuleFailure.isVisible) collapse()
    }

    /** Grows upward from the fixed bottom edge; the row rides on the top edge. */
    private fun expand() {
        val from = top
        views.capsuleFailure.isVisible = true
        if (isLaidOut && ValueAnimator.areAnimatorsEnabled()) {
            doOnNextLayout { resize(from, top) {} }
        }
    }

    private fun collapse() {
        val end = { views.capsuleFailure.isVisible = false }
        if (!isLaidOut || !ValueAnimator.areAnimatorsEnabled()) return end()
        resize(top, bottom - views.capsuleRow.bottom - paddingBottom, end)
    }

    private fun resize(from: Int, to: Int, end: () -> Unit) {
        resizing?.cancel()
        resizing = ValueAnimator.ofInt(from, to).apply {
            duration = 240
            interpolator = STANDARD
            addUpdateListener {
                top = it.animatedValue as Int
                invalidateOutline()
            }
            doOnEnd {
                resizing = null
                end()
            }
            start()
        }
    }

    /** Moves the capsule onto the page's bottom navigation during the hand-off. */
    fun morph(target: RectF, targetRadius: Float, progress: Float) {
        val from = morphFrom ?: Rect(left, top, right, bottom).also {
            morphFrom = it
            morphRadius = radius
        }
        left = lerp(from.left.toFloat(), target.left, progress).roundToInt()
        top = lerp(from.top.toFloat(), target.top, progress).roundToInt()
        right = lerp(from.right.toFloat(), target.right, progress).roundToInt()
        bottom = lerp(from.bottom.toFloat(), target.bottom, progress).roundToInt()
        radius = lerp(morphRadius, targetRadius, progress)
    }

    private fun lerp(from: Float, to: Float, t: Float) = from + (to - from) * t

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
        resizing?.cancel()
        super.onDetachedFromWindow()
    }

    private fun runSweep() {
        if (ValueAnimator.areAnimatorsEnabled() && !sweep.isStarted) sweep.start()
    }

    private companion object {
        const val ROW_HEIGHT_DP = 56f
        val STANDARD = PathInterpolator(.2f, 0f, 0f, 1f)
    }
}
