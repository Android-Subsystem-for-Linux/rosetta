package com.github.rosetta.app

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.util.AttributeSet
import android.view.Gravity
import android.view.View
import android.view.animation.AccelerateDecelerateInterpolator
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.graphics.ColorUtils
import com.google.android.material.color.MaterialColors
import kotlin.math.roundToInt

/** The key marks the active bootstrap step. Completed steps keep their own text and check mark. */
internal class DashboardProgressView(context: Context, attrs: AttributeSet?) :
    FrameLayout(context, attrs) {
    private val completedColor = context.getColor(R.color.launch_step_complete)
    private val ink = MaterialColors.getColor(this, android.R.attr.textColorPrimary)
    private val checkColor = context.getColor(R.color.launch_step_check)
    private val brush = Paint(Paint.ANTI_ALIAS_FLAG).apply { strokeCap = Paint.Cap.ROUND }
    private val rows = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPaddingRelative(dp(45), 0, 0, 0)
    }
    private val key = ImageView(context).apply {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(ColorUtils.setAlphaComponent(context.getColor(R.color.mascot_accent), 32))
        }
    }
    private val swing = ObjectAnimator.ofFloat(key, View.ROTATION, -7f, 6f).apply {
        duration = 1_300
        repeatMode = ValueAnimator.REVERSE
        repeatCount = ValueAnimator.INFINITE
        interpolator = AccelerateDecelerateInterpolator()
    }
    private var step = 0
    private var active: TextView? = null
    private var failed = false
    private var advance = false
    private var destination = Float.NaN

    init {
        setWillNotDraw(false)
        addView(rows, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
        addView(key, LayoutParams(dp(36), dp(36), Gravity.TOP or Gravity.START))
    }

    fun reset() {
        rows.removeAllViews()
        active = null
        step = 0
        failed = false
        advance = false
        destination = Float.NaN
        key.animate().cancel()
        key.setImageResource(R.drawable.launch_key)
        animateKey(isShown)
    }

    fun stage(label: Int) {
        if (label == step) return
        active?.apply {
            accessibilityLiveRegion = ACCESSIBILITY_LIVE_REGION_NONE
            setText(COMPLETED.getValue(step))
            textSize = 14f
            setTextColor(ColorUtils.setAlphaComponent(ink, 195))
            typeface = Typeface.DEFAULT
            minHeight = dp(27)
            advance = true
        }
        step = label
        active = TextView(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            includeFontPadding = false
            minHeight = dp(40)
            textSize = 17f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(ink)
            accessibilityLiveRegion = ACCESSIBILITY_LIVE_REGION_POLITE
            setText(label)
            rows.addView(this)
        }
    }

    fun fail(): String {
        failed = true
        animateKey(false)
        key.setImageResource(R.drawable.launch_step_error)
        active?.setText(R.string.status_startup_failed)
        return context.getString(step)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val row = active ?: return
        val target = row.top + (row.height - key.height) / 2f
        if (destination == target) return
        destination = target
        if (advance && isShown && ValueAnimator.areAnimatorsEnabled()) {
            key.animate().translationY(target).setDuration(200).start()
        } else {
            key.animate().cancel()
            key.translationY = target
        }
        advance = false
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        if (rows.childCount < 2) return
        val x = key.left + key.width / 2f
        val first = rows.getChildAt(0)
        val last = rows.getChildAt(rows.childCount - 1)
        brush.color = ColorUtils.setAlphaComponent(completedColor, 70)
        brush.strokeWidth = dp(1).toFloat()
        canvas.drawLine(
            x,
            first.height / 2f,
            x,
            last.top + last.height / 2f - key.height / 2f,
            brush,
        )
        for (i in 0 until rows.childCount - 1) {
            val row = rows.getChildAt(i)
            val y = row.top + row.height / 2f
            brush.color = completedColor
            canvas.drawCircle(x, y, dp(6).toFloat(), brush)
            brush.color = checkColor
            brush.strokeWidth = dp(1).toFloat()
            canvas.drawLine(x - dp(3), y, x - dp(1), y + dp(2), brush)
            canvas.drawLine(x - dp(1), y + dp(2), x + dp(3), y - dp(2), brush)
        }
    }

    override fun onVisibilityAggregated(isVisible: Boolean) {
        super.onVisibilityAggregated(isVisible)
        animateKey(isVisible && !failed)
    }

    private fun animateKey(visible: Boolean) {
        if (visible && ValueAnimator.areAnimatorsEnabled()) {
            if (!swing.isStarted) swing.start()
        } else {
            swing.cancel()
            key.rotation = 0f
        }
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()

    private companion object {
        val COMPLETED = mapOf(
            R.string.status_starting_engine to R.string.engine_connected,
            R.string.status_loading_image to R.string.image_imported,
            R.string.status_starting_dashboard to R.string.dashboard_started,
            R.string.status_signing_in to R.string.session_ready,
        )
    }
}
