package com.github.rosetta.app

import android.content.Context
import android.graphics.Typeface
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.view.isVisible
import com.github.rosetta.displaysys.LinuxInputCodec
import kotlin.math.roundToInt

/**
 * Scrollable extra-keys bar anchored flush above the Android soft keyboard in [DisplayActivity].
 */
internal class DisplayExtraKeysBar(
    private val context: Context,
    private val palette: DisplayPalette,
    private val onSendKeyTap: (Int) -> Unit,
    private val onToggleStickyModifier: (Int) -> Boolean,
    private val onSendCombo: (IntArray) -> Unit,
) {
    private val density = context.resources.displayMetrics.density
    private val stickyButtons = mutableMapOf<Int, TextView>()

    val view: HorizontalScrollView = buildBar().apply { isVisible = false }

    var isVisible: Boolean
        get() = view.isVisible
        set(value) {
            view.isVisible = value
        }

    fun refreshStickyModifiers(isActive: (Int) -> Boolean) {
        for ((code, btn) in stickyButtons) {
            palette.styleChip(btn, density, active = isActive(code))
        }
    }

    private fun buildBar(): HorizontalScrollView {
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        for ((label, code, sticky) in EXTRA_KEYS) {
            val btn = buildKeyChip(label) {
                if (sticky) {
                    val active = onToggleStickyModifier(code)
                    stickyButtons[code]?.let { palette.styleChip(it, density, active) }
                } else {
                    onSendKeyTap(code)
                    stickyButtons.values.forEach { palette.styleChip(it, density, active = false) }
                }
            }
            if (sticky) stickyButtons[code] = btn
            row.addView(btn)
            row.addView(spacer(6))
        }
        row.addView(
            buildKeyChip("Ctrl+C") {
                onSendCombo(intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_C))
            },
        )
        row.addView(spacer(6))
        row.addView(
            buildKeyChip("Ctrl+V") {
                onSendCombo(intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_V))
            },
        )
        row.addView(spacer(6))
        for ((label, code) in FUNCTION_KEYS) {
            row.addView(buildKeyChip(label) { onSendKeyTap(code) })
            row.addView(spacer(6))
        }
        return HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            setBackgroundColor(palette.cardBg)
            elevation = 8f * density
            addView(row)
        }
    }

    private fun buildKeyChip(label: String, onClick: () -> Unit): TextView =
        TextView(context).apply {
            text = label
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(11), dp(7), dp(11), dp(7))
            palette.styleChip(this, density, active = false)
            setOnClickListener { onClick() }
        }

    private fun spacer(widthDp: Int): View = View(context).apply {
        layoutParams = LinearLayout.LayoutParams(dp(widthDp), 1)
    }

    private fun dp(value: Int): Int = (value * density).roundToInt()

    private companion object {
        const val KEY_C = 46
        const val KEY_V = 47
        val EXTRA_KEYS = listOf(
            Triple("Esc", LinuxInputCodec.KEY_ESC, false),
            Triple("Tab", LinuxInputCodec.KEY_TAB, false),
            Triple("Ctrl", LinuxInputCodec.KEY_LEFTCTRL, true),
            Triple("Alt", LinuxInputCodec.KEY_LEFTALT, true),
            Triple("Shift", LinuxInputCodec.KEY_LEFTSHIFT, true),
            Triple("Super", LinuxInputCodec.KEY_LEFTMETA, true),
            Triple("←", LinuxInputCodec.KEY_LEFT, false),
            Triple("↑", LinuxInputCodec.KEY_UP, false),
            Triple("↓", LinuxInputCodec.KEY_DOWN, false),
            Triple("→", LinuxInputCodec.KEY_RIGHT, false),
            Triple("Home", LinuxInputCodec.KEY_HOME, false),
            Triple("End", LinuxInputCodec.KEY_END, false),
            Triple("PgUp", LinuxInputCodec.KEY_PAGEUP, false),
            Triple("PgDn", LinuxInputCodec.KEY_PAGEDOWN, false),
            Triple("Del", LinuxInputCodec.KEY_DELETE, false),
        )
        val FUNCTION_KEYS = listOf(
            "F1" to 59, "F2" to 60, "F3" to 61, "F4" to 62,
            "F5" to 63, "F6" to 64, "F7" to 65, "F8" to 66,
            "F9" to 67, "F10" to 68, "F11" to 87, "F12" to 88,
        )
    }
}
