package com.github.rosetta.app

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Rect
import android.graphics.drawable.GradientDrawable
import android.os.SystemClock
import android.view.View
import android.view.animation.LinearInterpolator
import android.view.animation.PathInterpolator
import android.webkit.WebView
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.animation.doOnEnd
import androidx.core.graphics.Insets
import androidx.core.splashscreen.SplashScreenViewProvider
import androidx.core.view.ViewCompat
import androidx.core.view.isVisible
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Continues the system portrait above the dashboard until Arcane has a drawable first page. */
@SuppressLint("ViewConstructor") // MainActivity constructs this view with its window callbacks.
internal class DashboardLaunchView(
    context: Context,
    private val surfaceColor: Int,
    private val onPanelShown: () -> Unit,
    onRetry: () -> Unit,
) : FrameLayout(context) {
    init {
        inflate(context, R.layout.launch_screen, this)
    }

    private val cover = findViewById<FrameLayout>(R.id.launch_cover)
    private val portrait = findViewById<ImageView>(R.id.launch_portrait)
    private val glint = findViewById<ImageView>(R.id.launch_glint)
    private val sheet = findViewById<ScrollView>(R.id.launch_sheet)
    private val content = findViewById<View>(R.id.launch_content)
    private val title = findViewById<TextView>(R.id.launch_title)
    private val message = findViewById<View>(R.id.launch_message)
    private val progress = findViewById<DashboardProgressView>(R.id.launch_steps)
    private val hint = findViewById<TextView>(R.id.launch_hint)
    private val retry = findViewById<Button>(R.id.launch_retry)
    private val details = findViewById<TextView>(R.id.launch_details)
    private val paper = GradientDrawable().apply {
        setColor(surfaceColor)
        val r = dp(24).toFloat()
        cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)
    }
    private val started = SystemClock.elapsedRealtime()
    private var bars = Insets.NONE
    private var hinge: Rect? = null
    private var iconOffsetX = 0f
    private var iconOffsetY = 0f
    private var splash: SplashScreenViewProvider? = null
    private var splashExit: ValueAnimator? = null
    private var reveal: ValueAnimator? = null
    private val showPanel = Runnable { displayPanel() }
    private val releaseSplash = Runnable { fadeSystemSplash() }

    val waitingForPanel: Boolean
        get() = !sheet.isVisible && remaining(PANEL_DELAY) > 0

    init {
        isClickable = true
        ViewCompat.setAccessibilityHeading(title, true)
        sheet.background = paper
        retry.setOnClickListener { onRetry() }
    }

    fun begin(firstStage: Int) {
        progress.reset()
        retry.isVisible = false
        details.isVisible = false
        sheet.scrollTo(0, 0)
        stage(firstStage)
        if (!sheet.isVisible) postDelayed(showPanel, remaining(PANEL_DELAY))
    }

    fun stage(label: Int) {
        progress.stage(label)
        hint.isVisible = label == R.string.status_loading_image
        if (hint.isVisible) hint.setText(R.string.status_image_hint)
        if (sheet.isVisible && splash == null && ValueAnimator.areAnimatorsEnabled()) {
            glint.animate().cancel()
            glint.alpha = 0f
            glint.scaleX = .7f
            glint.scaleY = .7f
            glint.animate().alpha(1f).scaleX(1f).scaleY(1f).setDuration(160).withEndAction {
                glint.animate().alpha(0f).scaleX(.85f).scaleY(.85f).setDuration(300).start()
            }.start()
        }
    }

    fun failed(error: Throwable) {
        cancelTimers()
        fadeSystemSplash()
        displayPanel()
        hint.isVisible = true
        hint.text = context.getString(R.string.status_failed_stage, progress.fail())
        details.text = error.message ?: error.javaClass.simpleName
        details.isVisible = true
        retry.isVisible = true
    }

    private fun displayPanel() {
        if (sheet.isVisible) return
        sheet.isVisible = true
        onPanelShown()
        if (ValueAnimator.areAnimatorsEnabled() && sheet.height > 0) {
            sheet.translationY = sheet.height.toFloat()
            sheet.animate().translationY(0f).setDuration(200).start()
        }
    }

    fun takeSystemSplash(provider: SplashScreenViewProvider) {
        if (!isAttachedToWindow || reveal != null) {
            provider.remove()
            return
        }
        val icon = provider.iconView
        if (icon.width > 0 && icon.height > 0) {
            val point = IntArray(2)
            val root = IntArray(2)
            icon.getLocationInWindow(point)
            cover.getLocationInWindow(root)
            iconOffsetX = point[0] - root[0] + (icon.width - cover.width) / 2f
            iconOffsetY = point[1] - root[1] + (icon.height - cover.height) / 2f
            // The platform surface can be the 192dp mask. The PNG includes the full 288dp canvas.
            requestLayout()
        }
        splash = provider
        portrait.alpha = 0f
        provider.view.setBackgroundColor(Color.TRANSPARENT)
        val end = provider.iconAnimationStartMillis + provider.iconAnimationDurationMillis
        val delay = (end - System.currentTimeMillis()).coerceAtLeast(0)
        if (retry.isVisible || delay == 0L || !ValueAnimator.areAnimatorsEnabled()) {
            fadeSystemSplash()
        } else {
            postDelayed(releaseSplash, delay)
        }
    }

    private fun fadeSystemSplash() {
        removeCallbacks(releaseSplash)
        val provider = splash ?: return
        if (splashExit != null) return
        val icon = provider.iconView
        if (icon.width == 0 || !ValueAnimator.areAnimatorsEnabled()) {
            portrait.alpha = 1f
            provider.remove()
            splash = null
            return
        }
        portrait.alpha = 1f
        splashExit = ObjectAnimator.ofFloat(icon, View.ALPHA, 1f, 0f).apply {
            duration = 100
            interpolator = LinearInterpolator()
            doOnEnd {
                provider.remove()
                splash = null
                splashExit = null
            }
            start()
        }
    }

    fun setSafeArea(insets: Insets, separatingHinge: Rect?) {
        bars = insets
        hinge = separatingHinge
        sheet.setPadding(insets.left, 0, insets.right, insets.bottom)
        requestLayout()
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
        val fold = hinge
        val left = if (fold != null && fold.height() > fold.width()) fold.right else 0
        val top = if (fold != null && fold.width() >= fold.height()) fold.bottom else bars.top
        val w = (measuredWidth - left).coerceAtLeast(0)
        val available = (measuredHeight - top).coerceAtLeast(0)
        val contentWidth = (w - sheet.paddingLeft - sheet.paddingRight).coerceAtLeast(0)
        content.measure(
            MeasureSpec.makeMeasureSpec(contentWidth, MeasureSpec.EXACTLY),
            MeasureSpec.UNSPECIFIED,
        )
        val h = max(
            (available * .31f).roundToInt(),
            content.measuredHeight + bars.bottom,
        ).coerceAtMost(available)
        sheet.measure(
            MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY),
        )
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val x = width - sheet.measuredWidth
        sheet.layout(x, height - sheet.measuredHeight, x + sheet.measuredWidth, height)
        val fold = hinge
        val artRight = fold?.takeIf { it.height() > it.width() }?.left ?: width
        val artBottom = fold?.takeIf { it.width() >= it.height() }?.top ?: height
        portrait.translationX = (artRight - width) / 2f + iconOffsetX
        val center = artBottom / 2f + iconOffsetY
        val limit = if (sheet.isVisible && x == 0) sheet.top - portrait.height / 3f else center
        portrait.translationY = min(center, limit) - height / 2f
        placeGlint()
    }

    /** Pins the glint to the key pupil of the portrait, following its translation and scale. */
    private fun placeGlint() {
        val scale = portrait.scaleX
        glint.x = portrait.x + portrait.width * (.5f + (.26f - .5f) * scale) - glint.width / 2f
        glint.y = portrait.y + portrait.height * (.5f + (.33f - .5f) * scale) - glint.height / 2f
    }

    fun handOff(web: WebView, frame: ArcanePage.Frame, onBars: () -> Unit, done: () -> Unit) {
        cancelTimers()
        fadeSystemSplash()
        sheet.animate().cancel()
        glint.animate().cancel()
        glint.alpha = 0f
        if (!ValueAnimator.areAnimatorsEnabled()) {
            onBars()
            done()
            return
        }
        val start = sheet.y
        val dock = frame.titleTop?.minus(title.top)
        val slide =
            !frame.reduceMotion && sheet.isVisible && hinge == null && width < height &&
                dock != null &&
                dock >= bars.top && dock < start
        val duration = when {
            frame.reduceMotion -> 80L
            slide -> SLIDE_MS
            else -> FADE_MS
        }
        var switchedBars = false
        val portraitY = portrait.translationY
        val animator = ValueAnimator.ofFloat(0f, duration.toFloat()).apply {
            this.duration = duration
            interpolator = LinearInterpolator()
            addUpdateListener {
                val ms = it.animatedValue as Float
                when {
                    slide -> dockSheet(web, ms, start, dock.toFloat(), portraitY)
                    frame.reduceMotion -> alpha = 1 - it.animatedFraction
                    else -> fadeThrough(web, it.animatedFraction)
                }
                if (!switchedBars && (if (slide) cover.alpha else alpha) < .5f) {
                    switchedBars = true
                    onBars()
                }
            }
            doOnEnd {
                reveal = null
                web.translationY = 0f
                web.scaleX = 1f
                web.scaleY = 1f
                if (!switchedBars) onBars()
                done()
            }
        }
        reveal = animator
        // The first frame that composites the page under the launch screen stalls the UI thread
        // (86 ms on sunstone). Draw the starting pose first and start the clock one frame later,
        // so the stall does not eat the beginning of the motion.
        animator.setCurrentFraction(0f)
        postOnAnimation { postOnAnimation { if (reveal === animator) animator.start() } }
    }

    /**
     * The panel rises until its title sits on the page h1, carrying the page with it, so the real
     * list comes up in place of the steps. The portrait glints once, then shrinks with the pink
     * band and fades as the band closes into the page header.
     */
    private fun dockSheet(web: WebView, ms: Float, start: Float, dock: Float, portraitY: Float) {
        val lift = STANDARD.getInterpolation(phase(ms, 0f, 400f))
        val edge = start + (dock - start) * lift
        web.translationY = edge - dock
        sheet.y = edge
        cover.clipBounds = Rect(0, 0, width, edge.roundToInt())
        val r = dp(24) * (1 - lift)
        paper.cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)

        // Steps leave first, so the cross-fade below only blends the title onto the page h1.
        val steps = phase(ms, 0f, 80f)
        message.alpha = 1 - steps
        message.translationY = -dp(6) * steps
        sheet.alpha = 1 - phase(ms, 140f, 280f)

        // The portrait shrinks with the pink band above the sheet and settles into the header.
        val center = portrait.top + portrait.height / 2f + portraitY
        val header = dock - bars.top
        val end = (header * .8f / (portrait.height * CHARACTER_SHARE)).coerceIn(.1f, 1f)
        val scale = 1 - (1 - end) * lift
        portrait.scaleX = scale
        portrait.scaleY = scale
        portrait.translationY = portraitY + ((bars.top + dock) / 2f - center) * lift
        portrait.alpha = 1 - phase(lift, .55f, .95f)
        placeGlint()
        glint.alpha = phase(ms, 0f, 70f) - phase(ms, 70f, 220f)
        glint.scaleX = (.7f + .5f * phase(ms, 0f, 220f)) * scale
        glint.scaleY = glint.scaleX

        cover.alpha = 1 - phase(ms, 300f, SLIDE_MS.toFloat())
    }

    /** Wide layouts, prompts and pages that arrive first fade through: the page settles from 97 %. */
    private fun fadeThrough(web: WebView, fraction: Float) {
        val settle = EMPHASIZED_DECELERATE.getInterpolation(fraction)
        alpha = 1 - phase(fraction, 0f, .7f)
        portrait.scaleX = 1 + .06f * settle
        portrait.scaleY = portrait.scaleX
        web.scaleX = .97f + .03f * settle
        web.scaleY = web.scaleX
    }

    private fun phase(value: Float, from: Float, to: Float) =
        ((value - from) / (to - from)).coerceIn(0f, 1f)

    override fun onDetachedFromWindow() {
        cancelTimers()
        reveal?.removeAllListeners()
        reveal?.cancel()
        sheet.animate().cancel()
        glint.animate().cancel()
        splashExit?.removeAllListeners()
        splashExit?.cancel()
        splash?.remove()
        splash = null
        super.onDetachedFromWindow()
    }

    private fun cancelTimers() {
        removeCallbacks(showPanel)
        removeCallbacks(releaseSplash)
    }

    private fun remaining(delay: Long) =
        (started + delay - SystemClock.elapsedRealtime()).coerceAtLeast(0)

    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()

    private companion object {
        const val PANEL_DELAY = 900L
        const val SLIDE_MS = 420L
        const val FADE_MS = 260L

        // Portrait circle diameter over the 288dp canvas (190.1dp, see docs/design/splash-screen.md).
        const val CHARACTER_SHARE = .66f

        // Material 3 easing: standard starts from rest for the docking sheet; emphasized
        // decelerate settles the small scale of the fade-through.
        val STANDARD = PathInterpolator(.2f, 0f, 0f, 1f)
        val EMPHASIZED_DECELERATE = PathInterpolator(.05f, .7f, .1f, 1f)
    }
}
