package com.github.rosetta.app

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.view.MotionEvent
import android.view.View
import android.view.animation.DecelerateInterpolator
import android.widget.FrameLayout
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import kotlin.math.hypot
import kotlin.math.roundToInt

/**
 * 2D draggable, edge-snapping floating control orb rendered above [android.view.SurfaceView].
 *
 * Positions itself exclusively via [FrameLayout.LayoutParams.leftMargin] and
 * [FrameLayout.LayoutParams.topMargin] instead of `translationX`/`translationY` so Android
 * updates real layout bounds and the underlying SurfaceView transparent region without clipping.
 */
@SuppressLint("ViewConstructor")
internal class DisplayFloatingOrb(
    context: Context,
    private val palette: DisplayPalette,
    private val onTap: () -> Unit,
    private val onPositionSettled: (onRight: Boolean, yFraction: Float) -> Unit,
) : View(context) {
    private val density = context.resources.displayMetrics.density
    val sizePx: Int = (ORB_SIZE_DP * density).roundToInt()
    private val edgeMarginPx: Int = (EDGE_MARGIN_DP * density).roundToInt()
    private val dragSlopPx: Float = DRAG_SLOP_DP * density

    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = palette.cardBg
    }
    private val ringPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 1.5f * density
        color = palette.primary
    }
    private val barPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = palette.primary
    }

    private var parentW = 0
    private var parentH = 0
    private var safeInsets = Insets.NONE
    private var dockedRight = true
    private var yFraction = 0.34f
    private var hasPlaced = false

    private var snapAnimator: ValueAnimator? = null
    private val dimRunnable = Runnable {
        animate().alpha(IDLE_ALPHA).setDuration(240L).start()
    }

    private var downRawX = 0f
    private var downRawY = 0f
    private var startLeft = 0
    private var startTop = 0
    private var dragging = false
    private val exclusionRect = Rect()
    private val exclusionRects = listOf(exclusionRect)

    init {
        elevation = 8f * density
        contentDescription = context.getString(R.string.display_controls_cd)
        scheduleIdleDim()
    }

    fun configurePosition(onRight: Boolean, fractionY: Float) {
        dockedRight = onRight
        yFraction = fractionY.coerceIn(0f, 1f)
        if (parentW > 0 && parentH > 0) {
            applyDockedMargins()
        }
    }

    fun updateBounds(width: Int, height: Int, insets: Insets) {
        if (width <= 0 || height <= 0) return
        val changed = width != parentW || height != parentH || insets != safeInsets
        parentW = width
        parentH = height
        safeInsets = insets
        if (!hasPlaced || (changed && !dragging && snapAnimator?.isRunning != true)) {
            applyDockedMargins()
            hasPlaced = true
        }
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val w = right - left
        val h = bottom - top
        if (w > 0 && h > 0) {
            exclusionRect.set(0, 0, w, h)
            ViewCompat.setSystemGestureExclusionRects(this, exclusionRects)
        }
    }

    fun wakeUp() {
        removeCallbacks(dimRunnable)
        animate().cancel()
        alpha = 1.0f
        scheduleIdleDim()
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(dimRunnable)
        snapAnimator?.cancel()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val radius = (width.coerceAtMost(height) / 2f) - ringPaint.strokeWidth
        canvas.drawCircle(cx, cy, radius, fillPaint)
        canvas.drawCircle(cx, cy, radius, ringPaint)

        // Three crisp centered horizontal control bars (rose-plum accent).
        val barW = 16f * density
        val barH = 2.4f * density
        val gap = 5.2f * density
        val r = barH / 2f
        for (idx in -1..1) {
            val top = cy + idx * gap - barH / 2f
            val half = if (idx == 0) barW * 0.5f else barW * 0.36f
            canvas.drawRoundRect(cx - half, top, cx + half, top + barH, r, r, barPaint)
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        val lp = layoutParams as? FrameLayout.LayoutParams ?: return false
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                snapAnimator?.cancel()
                removeCallbacks(dimRunnable)
                animate().cancel()
                alpha = 1.0f
                downRawX = event.rawX
                downRawY = event.rawY
                startLeft = lp.leftMargin
                startTop = lp.topMargin
                dragging = false
                return true
            }

            MotionEvent.ACTION_MOVE -> {
                val dx = event.rawX - downRawX
                val dy = event.rawY - downRawY
                if (!dragging && hypot(dx, dy) > dragSlopPx) {
                    dragging = true
                }
                if (dragging) {
                    val (minX, maxX) = horizontalRange()
                    val (minY, maxY) = verticalRange()
                    val nextLeft = (startLeft + dx.roundToInt()).coerceIn(minX, maxX)
                    val nextTop = (startTop + dy.roundToInt()).coerceIn(minY, maxY)
                    setMargins(nextLeft, nextTop)
                }
                return true
            }

            MotionEvent.ACTION_UP -> {
                if (!dragging) {
                    scheduleIdleDim()
                    onTap()
                } else {
                    snapToNearestEdge(lp.leftMargin, lp.topMargin)
                }
                return true
            }

            MotionEvent.ACTION_CANCEL -> {
                if (dragging) {
                    snapToNearestEdge(lp.leftMargin, lp.topMargin)
                } else {
                    scheduleIdleDim()
                }
                return true
            }
        }
        return super.onTouchEvent(event)
    }

    private fun snapToNearestEdge(currentLeft: Int, currentTop: Int) {
        val (minX, maxX) = horizontalRange()
        val (minY, maxY) = verticalRange()
        val clampedTop = currentTop.coerceIn(minY, maxY)
        val center = currentLeft + sizePx / 2f
        val snapRight = center >= parentW / 2f
        val targetLeft = if (snapRight) maxX else minX

        dockedRight = snapRight
        val spanY = (maxY - minY).coerceAtLeast(1)
        yFraction = ((clampedTop - minY).toFloat() / spanY).coerceIn(0f, 1f)
        onPositionSettled(dockedRight, yFraction)

        snapAnimator?.cancel()
        snapAnimator = ValueAnimator.ofInt(currentLeft, targetLeft).apply {
            duration = SNAP_DURATION_MS
            interpolator = DecelerateInterpolator()
            addUpdateListener { anim ->
                setMargins(anim.animatedValue as Int, clampedTop)
            }
            start()
        }
        scheduleIdleDim()
    }

    private fun applyDockedMargins() {
        val (minX, maxX) = horizontalRange()
        val (minY, maxY) = verticalRange()
        val left = if (dockedRight) maxX else minX
        val top = (minY + ((maxY - minY) * yFraction).roundToInt()).coerceIn(minY, maxY)
        setMargins(left, top)
    }

    private fun setMargins(left: Int, top: Int) {
        val lp = layoutParams as? FrameLayout.LayoutParams ?: return
        if (lp.leftMargin == left && lp.topMargin == top) return
        lp.leftMargin = left
        lp.topMargin = top
        layoutParams = lp
    }

    private fun horizontalRange(): Pair<Int, Int> {
        val minX = safeInsets.left + edgeMarginPx
        val maxX = (parentW - safeInsets.right - sizePx - edgeMarginPx).coerceAtLeast(minX)
        return minX to maxX
    }

    private fun verticalRange(): Pair<Int, Int> {
        val minY = safeInsets.top + edgeMarginPx
        val maxY = (parentH - safeInsets.bottom - sizePx - edgeMarginPx).coerceAtLeast(minY)
        return minY to maxY
    }

    private fun scheduleIdleDim() {
        removeCallbacks(dimRunnable)
        postDelayed(dimRunnable, IDLE_DIM_DELAY_MS)
    }

    private companion object {
        const val ORB_SIZE_DP = 46f
        const val EDGE_MARGIN_DP = 8f
        const val DRAG_SLOP_DP = 7f
        const val IDLE_ALPHA = 0.78f
        const val IDLE_DIM_DELAY_MS = 2500L
        const val SNAP_DURATION_MS = 180L
    }
}
