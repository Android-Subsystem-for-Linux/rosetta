package com.github.rosetta.app

import android.content.Context
import android.graphics.Typeface
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.graphics.Insets
import androidx.core.view.isVisible
import com.github.rosetta.displaysys.DisplayInputBridge
import com.github.rosetta.displaysys.LinuxInputCodec
import kotlin.math.roundToInt

/**
 * Responsive, scrollable bottom settings sheet for [DisplayActivity].
 * Fits cleanly in both narrow portrait and short landscape viewports without clipping.
 */
internal class DisplaySettingsSheet(
    private val context: Context,
    private val palette: DisplayPalette,
    private val callbacks: Callbacks,
) {
    interface Callbacks {
        fun onScaleSelected(scaleChoice: Float)
        fun onTouchModeSelected(mode: DisplayInputBridge.TouchMode)
        fun onToggleMouseButtons(): Boolean
        fun onSensitivitySelected(sensitivity: Float)
        fun onToggleNaturalScroll(): Boolean
        fun onOrientationSelected(mode: DisplayPreferences.OrientationMode)
        fun onResetZoom()
        fun onSendCombo(vararg evdevCodes: Int)
        fun onDismiss()
    }

    private val density = context.resources.displayMetrics.density

    val root: FrameLayout
    private val card: LinearLayout
    private val scrollView: ScrollView
    private val statusLabel: TextView
    private val hudLabel: TextView
    private val resetZoomButton: TextView
    private val mouseButtonsChip: TextView
    private val naturalScrollChip: TextView

    private val scaleButtons = mutableMapOf<Float, TextView>()
    private val modeButtons = mutableMapOf<DisplayInputBridge.TouchMode, TextView>()
    private val sensitivityButtons = mutableMapOf<Float, TextView>()
    private val orientationButtons = mutableMapOf<DisplayPreferences.OrientationMode, TextView>()
    private var maxScrollHeightPx = Int.MAX_VALUE

    var isOpen: Boolean
        get() = root.isVisible
        set(value) {
            root.isVisible = value
        }

    init {
        statusLabel = TextView(context).apply {
            setTextColor(palette.muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
            typeface = Typeface.MONOSPACE
        }
        hudLabel = TextView(context).apply {
            setTextColor(palette.muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            text = context.getString(R.string.display_hud_default)
        }
        resetZoomButton = buildChip(context.getString(R.string.display_reset_zoom)) {
            callbacks.onResetZoom()
        }.apply { isVisible = false }
        mouseButtonsChip = buildChip(context.getString(R.string.display_mouse_buttons_toggle)) {
            val shown = callbacks.onToggleMouseButtons()
            palette.styleChip(mouseButtonsChip, density, active = shown)
        }
        naturalScrollChip = buildChip(context.getString(R.string.display_natural_scroll)) {
            val natural = callbacks.onToggleNaturalScroll()
            palette.styleChip(naturalScrollChip, density, active = natural)
        }

        val body = buildSheetBody()
        scrollView = object : ScrollView(context) {
            override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
                val capped = if (maxScrollHeightPx < Int.MAX_VALUE) {
                    MeasureSpec.makeMeasureSpec(maxScrollHeightPx, MeasureSpec.AT_MOST)
                } else {
                    heightMeasureSpec
                }
                super.onMeasure(widthMeasureSpec, capped)
            }
        }.apply {
            isVerticalScrollBarEnabled = false
            addView(body)
        }
        card = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = palette.pillDrawable(density, palette.cardBg, palette.border, 20f)
            elevation = 12f * density
            setPadding(dp(16), dp(14), dp(16), dp(14))
            isClickable = true
            addView(buildHeader())
            addView(
                scrollView,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = dp(8) },
            )
        }

        root = FrameLayout(context).apply {
            setBackgroundColor(palette.scrim)
            elevation = 16f * density
            isClickable = true
            isVisible = false
            setOnClickListener { callbacks.onDismiss() }
            addView(
                card,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL,
                ),
            )
        }
    }

    fun updateLayoutBounds(parentW: Int, parentH: Int, insets: Insets) {
        if (parentW <= 0 || parentH <= 0) return
        val horizMargin = dp(10)
        val availW = (parentW - insets.left - insets.right - horizMargin * 2).coerceAtLeast(dp(240))
        val cardW = availW.coerceAtMost(dp(460))
        val lp = card.layoutParams as FrameLayout.LayoutParams
        lp.width = cardW
        lp.leftMargin = insets.left + horizMargin
        lp.rightMargin = insets.right + horizMargin
        lp.bottomMargin = insets.bottom + dp(10)
        card.layoutParams = lp

        maxScrollHeightPx = ((parentH - insets.top - insets.bottom) * 0.62f)
            .roundToInt()
            .coerceAtLeast(dp(160))
        scrollView.requestLayout()
    }

    fun syncState(
        scaleChoice: Float,
        touchMode: DisplayInputBridge.TouchMode,
        sensitivity: Float,
        naturalScroll: Boolean,
        showMouseButtons: Boolean,
        orientation: DisplayPreferences.OrientationMode,
        zoom: Float,
    ) {
        scaleButtons.forEach { (k, v) -> palette.styleChip(v, density, active = k == scaleChoice) }
        modeButtons.forEach { (k, v) -> palette.styleChip(v, density, active = k == touchMode) }
        sensitivityButtons.forEach { (k, v) ->
            palette.styleChip(
                v,
                density,
                active =
                    k == sensitivity,
            )
        }
        orientationButtons.forEach { (k, v) ->
            palette.styleChip(
                v,
                density,
                active =
                    k == orientation,
            )
        }
        palette.styleChip(mouseButtonsChip, density, active = showMouseButtons)
        palette.styleChip(naturalScrollChip, density, active = naturalScroll)
        resetZoomButton.isVisible = zoom > 1.02f
    }

    fun updateStatus(statusText: String, hudText: String) {
        statusLabel.text = statusText
        hudLabel.text = hudText
    }

    private fun buildHeader(): LinearLayout {
        val titleCol = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            addView(
                TextView(context).apply {
                    setText(R.string.display_sheet_title)
                    setTextColor(palette.ink)
                    setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
                    typeface = Typeface.DEFAULT_BOLD
                },
            )
            addView(statusLabel)
        }
        val doneBtn = buildChip(context.getString(R.string.display_done)) {
            callbacks.onDismiss()
        }.also { palette.styleChip(it, density, active = true) }

        return LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(
                titleCol,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
            )
            addView(doneBtn)
        }
    }

    private fun buildSheetBody(): LinearLayout {
        val col = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
        }
        col.addView(
            buildSection(R.string.display_scale_label) { row ->
                val presets = listOf(
                    DisplayPreferences.SCALE_AUTO to context.getString(R.string.display_scale_auto),
                    1.0f to "1.0x",
                    1.5f to "1.5x",
                    2.0f to "2.0x",
                    2.5f to "2.5x",
                    3.0f to "3.0x",
                )
                for ((value, label) in presets) {
                    val btn = buildChip(label) {
                        scaleButtons.forEach { (k, v) -> palette.styleChip(v, density, k == value) }
                        callbacks.onScaleSelected(value)
                    }
                    scaleButtons[value] = btn
                    row.addView(btn)
                    row.addView(spacer(6))
                }
                row.addView(resetZoomButton)
            },
        )
        col.addView(
            buildSection(R.string.display_input_label) { row ->
                val modes = listOf(
                    DisplayInputBridge.TouchMode.TOUCHPAD to R.string.display_mode_pad,
                    DisplayInputBridge.TouchMode.TOUCH_POINTER to R.string.display_mode_pointer,
                    DisplayInputBridge.TouchMode.MULTITOUCH to R.string.display_mode_multitouch,
                )
                for ((mode, resId) in modes) {
                    val btn = buildChip(context.getString(resId)) {
                        modeButtons.forEach { (k, v) -> palette.styleChip(v, density, k == mode) }
                        callbacks.onTouchModeSelected(mode)
                    }
                    modeButtons[mode] = btn
                    row.addView(btn)
                    row.addView(spacer(6))
                }
                row.addView(mouseButtonsChip)
            },
        )
        col.addView(
            buildSection(R.string.display_sensitivity_label) { row ->
                val speeds = listOf(
                    0.7f to R.string.display_speed_slow,
                    1.0f to R.string.display_speed_medium,
                    1.4f to R.string.display_speed_fast,
                    2.0f to R.string.display_speed_ultra,
                )
                for ((value, resId) in speeds) {
                    val btn = buildChip(context.getString(resId)) {
                        sensitivityButtons.forEach { (k, v) ->
                            palette.styleChip(v, density, k == value)
                        }
                        callbacks.onSensitivitySelected(value)
                    }
                    sensitivityButtons[value] = btn
                    row.addView(btn)
                    row.addView(spacer(6))
                }
                row.addView(naturalScrollChip)
            },
        )
        col.addView(
            buildSection(R.string.display_orientation_label) { row ->
                val modes = listOf(
                    DisplayPreferences.OrientationMode.AUTO to R.string.display_orient_auto,
                    DisplayPreferences.OrientationMode.LANDSCAPE to R.string.display_orient_land,
                    DisplayPreferences.OrientationMode.PORTRAIT to R.string.display_orient_port,
                )
                for ((mode, resId) in modes) {
                    val btn = buildChip(context.getString(resId)) {
                        orientationButtons.forEach { (k, v) ->
                            palette.styleChip(v, density, k == mode)
                        }
                        callbacks.onOrientationSelected(mode)
                    }
                    orientationButtons[mode] = btn
                    row.addView(btn)
                    row.addView(spacer(6))
                }
            },
        )
        col.addView(
            buildSection(R.string.display_shortcuts_label) { row ->
                addShortcut(
                    row,
                    context.getString(R.string.display_shortcut_terminal),
                    LinuxInputCodec.KEY_LEFTMETA,
                    LinuxInputCodec.KEY_ENTER,
                )
                addShortcut(
                    row,
                    context.getString(R.string.display_shortcut_launcher),
                    LinuxInputCodec.KEY_LEFTMETA,
                    LinuxInputCodec.KEY_SPACE,
                )
                addShortcut(row, "Alt+Tab", LinuxInputCodec.KEY_LEFTALT, LinuxInputCodec.KEY_TAB)
                addShortcut(row, "Alt+F4", LinuxInputCodec.KEY_LEFTALT, KEY_F4)
            },
        )
        col.addView(
            TextView(context).apply {
                setText(R.string.display_gestures_guide)
                setTextColor(palette.muted)
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
                setLineSpacing(dp(2).toFloat(), 1.0f)
                setPadding(0, dp(10), 0, dp(4))
            },
        )
        col.addView(
            hudLabel,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(4) },
        )
        return col
    }

    private fun addShortcut(row: LinearLayout, label: String, vararg codes: Int) {
        row.addView(
            buildChip(label) {
                callbacks.onSendCombo(*codes)
                callbacks.onDismiss()
            },
        )
        row.addView(spacer(6))
    }

    private fun buildSection(titleRes: Int, populate: (LinearLayout) -> Unit): LinearLayout {
        val label = TextView(context).apply {
            setText(titleRes)
            setTextColor(palette.muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
            typeface = Typeface.DEFAULT_BOLD
            setPadding(0, dp(8), 0, dp(5))
        }
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        populate(row)
        val scroller = HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            addView(row)
        }
        return LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            addView(label)
            addView(scroller)
        }
    }

    private fun buildChip(label: String, onClick: () -> Unit): TextView = TextView(context).apply {
        text = label
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
        typeface = Typeface.DEFAULT_BOLD
        setPadding(dp(12), dp(7), dp(12), dp(7))
        palette.styleChip(this, density, active = false)
        setOnClickListener { onClick() }
    }

    private fun spacer(widthDp: Int): View = View(context).apply {
        layoutParams = LinearLayout.LayoutParams(dp(widthDp), 1)
    }

    private fun dp(value: Int): Int = (value * density).roundToInt()

    private companion object {
        const val KEY_F4 = 62
    }
}
