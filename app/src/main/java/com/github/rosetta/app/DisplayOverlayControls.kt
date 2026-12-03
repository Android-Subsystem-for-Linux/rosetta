package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.graphics.Insets
import androidx.core.view.isVisible
import com.github.rosetta.displaysys.DisplayInputBridge
import com.github.rosetta.displaysys.DisplayState
import com.github.rosetta.displaysys.LinuxInputCodec
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Solid, zero-blur floating controls for [DisplayActivity]: draggable top-center capsule,
 * expandable action bar, settings card, extra-keys bar, and connecting backdrop.
 */
internal class DisplayOverlayControls(
    private val context: Context,
    dark: Boolean,
    oled: Boolean,
    private val callbacks: Callbacks,
) {
    interface Callbacks {
        fun onToggleTouchMode(): DisplayInputBridge.TouchMode
        fun onToggleKeyboard(show: Boolean)
        fun onScaleSelected(scale: Float)
        fun onSensitivitySelected(sensitivity: Float)
        fun onOrientationSelected(mode: OrientationMode)
        fun onSendKeyTap(evdevCode: Int)
        fun onToggleStickyModifier(evdevCode: Int): Boolean
        fun onSendCombo(vararg evdevCodes: Int)
        fun onClose()
    }

    enum class OrientationMode { AUTO, LANDSCAPE, PORTRAIT }

    private data class Palette(
        val canvasBackdrop: Int,
        val connectingBg: Int,
        val cardBg: Int,
        val chipBg: Int,
        val border: Int,
        val ink: Int,
        val muted: Int,
        val primary: Int,
        val onPrimary: Int,
    )

    private val density = context.resources.displayMetrics.density
    private val palette = buildPalette(dark, oled)

    val root: FrameLayout = FrameLayout(context)
    val canvasColor: Int get() = palette.canvasBackdrop

    private val connectingBackdrop: FrameLayout
    private val connectingText: TextView
    private val topHost: LinearLayout
    private val collapsedHandle: LinearLayout
    private val expandedBar: LinearLayout
    private val statusChip: TextView
    private val touchButton: TextView
    private val keyboardButton: TextView
    private val settingsButton: TextView
    private val settingsCard: LinearLayout
    private val hudLabel: TextView
    private val extraKeysScroll: HorizontalScrollView
    private val stickyButtons = mutableMapOf<Int, TextView>()
    private val scaleButtons = mutableMapOf<Float, TextView>()
    private val sensitivityButtons = mutableMapOf<Float, TextView>()
    private val orientationButtons = mutableMapOf<OrientationMode, TextView>()

    private var expanded = false
    private var settingsOpen = false
    private var keyboardOpen = false
    private var dragOffsetX = 0f

    init {
        connectingText = buildConnectingText()
        connectingBackdrop = FrameLayout(context).apply {
            setBackgroundColor(palette.connectingBg)
            addView(
                connectingText,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.CENTER,
                ),
            )
        }
        root.addView(
            connectingBackdrop,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        topHost = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
        }
        collapsedHandle = buildCollapsedHandle()
        statusChip = buildStatusChip()
        touchButton = buildActionButton(context.getString(R.string.display_mode_touch)) {
            updateTouchModeButton(callbacks.onToggleTouchMode())
        }
        keyboardButton = buildActionButton(context.getString(R.string.display_keys)) {
            setKeyboardVisible(!keyboardOpen)
            callbacks.onToggleKeyboard(keyboardOpen)
        }
        settingsButton = buildActionButton(context.getString(R.string.display_settings)) {
            settingsOpen = !settingsOpen
            settingsCard.isVisible = settingsOpen
            styleChip(settingsButton, active = settingsOpen)
        }
        expandedBar = buildExpandedBar()
        hudLabel = TextView(context).apply {
            setTextColor(palette.muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            text = context.getString(R.string.display_hud_default)
        }
        settingsCard = buildSettingsCard().apply { isVisible = false }

        topHost.addView(collapsedHandle)
        topHost.addView(expandedBar)
        topHost.addView(
            settingsCard,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        root.addView(
            topHost,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL,
            ),
        )

        extraKeysScroll = buildExtraKeysBar().apply { isVisible = false }
        root.addView(
            extraKeysScroll,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            ),
        )

        updateScaleHighlight(1.0f)
        updateSensitivityHighlight(1.4f)
        updateOrientationHighlight(OrientationMode.AUTO)
        updateTouchModeButton(DisplayInputBridge.TouchMode.DIRECT)
        installHandleDragAndTap()
    }

    private fun buildConnectingText(): TextView = TextView(context).apply {
        setText(R.string.display_connecting)
        setTextColor(palette.ink)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
        typeface = Typeface.DEFAULT_BOLD
        gravity = Gravity.CENTER
    }

    private fun buildExpandedBar(): LinearLayout {
        val closeButton = buildActionButton(context.getString(R.string.display_close)) {
            callbacks.onClose()
        }
        return LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = solidPill(palette.cardBg, palette.border, 999f)
            elevation = 6f * density
            setPadding(dp(8), dp(4), dp(8), dp(4))
            isVisible = false
            addView(statusChip)
            addView(spacer(6))
            addView(touchButton)
            addView(spacer(4))
            addView(keyboardButton)
            addView(spacer(4))
            addView(settingsButton)
            addView(spacer(4))
            addView(closeButton)
        }
    }

    fun setSafeInsets(insets: Insets) {
        val lp = topHost.layoutParams as FrameLayout.LayoutParams
        lp.topMargin = insets.top + dp(8)
        topHost.layoutParams = lp
        extraKeysScroll.setPadding(
            insets.left + dp(8),
            dp(6),
            insets.right + dp(8),
            insets.bottom + dp(6),
        )
    }

    fun setConnecting(connecting: Boolean, detail: String? = null) {
        connectingBackdrop.isVisible = connecting
        if (detail != null) {
            connectingText.text = detail
        }
    }

    fun updateState(state: DisplayState) {
        val hz = if (state.refreshMhz > 0) (state.refreshMhz / 1000) else 60
        statusChip.text = if (state.height > 0) {
            context.getString(R.string.display_status_res, state.height, hz)
        } else {
            context.getString(R.string.display_status_hz, hz)
        }
        val renderer = state.gpuRenderer.ifBlank { "GPU" }
        hudLabel.text = if (state.pointerLocked) {
            context.getString(R.string.display_hud_locked_format, renderer)
        } else {
            context.getString(R.string.display_hud_format, renderer)
        }
        if (state.connected && state.surfaceAttached) {
            connectingBackdrop.isVisible = false
        } else if (!state.connected) {
            connectingText.setText(R.string.display_connecting)
            connectingBackdrop.isVisible = true
        }
    }

    fun setKeyboardVisible(visible: Boolean) {
        keyboardOpen = visible
        extraKeysScroll.isVisible = visible
        styleChip(keyboardButton, active = visible)
    }

    fun refreshStickyModifiers(isActive: (Int) -> Boolean) {
        for ((code, view) in stickyButtons) {
            styleChip(view, active = isActive(code))
        }
    }

    fun collapseOverlayIfOpen(): Boolean {
        if (!expanded && !settingsOpen) return false
        expanded = false
        settingsOpen = false
        expandedBar.isVisible = false
        settingsCard.isVisible = false
        collapsedHandle.isVisible = true
        styleChip(settingsButton, active = false)
        return true
    }

    private fun buildCollapsedHandle(): LinearLayout {
        val pill = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            background = solidPill(palette.cardBg, palette.border, 999f)
            elevation = 6f * density
            minimumWidth = dp(64)
            minimumHeight = dp(28)
            setPadding(dp(14), dp(6), dp(14), dp(6))
        }
        val grabber = View(context).apply {
            background = GradientDrawable().apply {
                setColor(palette.primary)
                cornerRadius = dp(2).toFloat()
            }
        }
        pill.addView(grabber, LinearLayout.LayoutParams(dp(28), dp(4)))
        return pill
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun installHandleDragAndTap() {
        var downRawX = 0f
        var startOffset = 0f
        var dragging = false
        collapsedHandle.setOnTouchListener { _, event ->
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downRawX = event.rawX
                    startOffset = dragOffsetX
                    dragging = false
                    true
                }

                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downRawX
                    if (abs(dx) > dp(6)) dragging = true
                    if (dragging) {
                        val maxShift = ((root.width - topHost.width).coerceAtLeast(0) / 2f)
                        dragOffsetX = (startOffset + dx).coerceIn(-maxShift, maxShift)
                        topHost.translationX = dragOffsetX
                    }
                    true
                }

                MotionEvent.ACTION_UP -> {
                    if (!dragging) {
                        expanded = true
                        collapsedHandle.isVisible = false
                        expandedBar.isVisible = true
                        topHost.translationX = 0f
                        dragOffsetX = 0f
                    }
                    true
                }

                else -> false
            }
        }
        statusChip.setOnClickListener { collapseOverlayIfOpen() }
    }

    private fun buildStatusChip(): TextView = TextView(context).apply {
        setTextColor(palette.muted)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
        typeface = Typeface.MONOSPACE
        setPadding(dp(8), dp(5), dp(8), dp(5))
        text = context.getString(R.string.display_status_hz, 60)
    }

    private fun buildActionButton(label: String, onClick: () -> Unit): TextView =
        TextView(context).apply {
            text = label
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(10), dp(6), dp(10), dp(6))
            styleChip(this, active = false)
            setOnClickListener { onClick() }
        }

    private fun buildSettingsCard(): LinearLayout {
        val card = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = solidPill(palette.cardBg, palette.border, 16f)
            elevation = 8f * density
            setPadding(dp(14), dp(12), dp(14), dp(12))
        }
        card.addView(
            buildOptionRow(context.getString(R.string.display_scale_label)) { row ->
                for (scale in listOf(1.0f, 1.5f, 2.0f)) {
                    val btn = buildActionButton("${scale}x") {
                        updateScaleHighlight(scale)
                        callbacks.onScaleSelected(scale)
                    }
                    scaleButtons[scale] = btn
                    row.addView(btn)
                    row.addView(spacer(4))
                }
            },
        )
        card.addView(
            buildOptionRow(context.getString(R.string.display_sensitivity_label)) { row ->
                for (sens in listOf(1.0f, 1.4f, 2.0f)) {
                    val btn = buildActionButton("${sens}x") {
                        updateSensitivityHighlight(sens)
                        callbacks.onSensitivitySelected(sens)
                    }
                    sensitivityButtons[sens] = btn
                    row.addView(btn)
                    row.addView(spacer(4))
                }
            },
        )
        card.addView(
            buildOptionRow(context.getString(R.string.display_orientation_label)) { row ->
                val labels = listOf(
                    OrientationMode.AUTO to R.string.display_orient_auto,
                    OrientationMode.LANDSCAPE to R.string.display_orient_land,
                    OrientationMode.PORTRAIT to R.string.display_orient_port,
                )
                for ((mode, resId) in labels) {
                    val btn = buildActionButton(context.getString(resId)) {
                        updateOrientationHighlight(mode)
                        callbacks.onOrientationSelected(mode)
                    }
                    orientationButtons[mode] = btn
                    row.addView(btn)
                    row.addView(spacer(4))
                }
            },
        )
        card.addView(
            buildOptionRow(context.getString(R.string.display_shortcuts_label)) { row ->
                row.addView(
                    buildActionButton("Alt+Tab") {
                        callbacks.onSendCombo(LinuxInputCodec.KEY_LEFTALT, LinuxInputCodec.KEY_TAB)
                    },
                )
                row.addView(spacer(4))
                row.addView(
                    buildActionButton("Alt+F4") {
                        callbacks.onSendCombo(LinuxInputCodec.KEY_LEFTALT, 62)
                    },
                )
                row.addView(spacer(4))
                row.addView(
                    buildActionButton("Super+Space") {
                        callbacks.onSendCombo(
                            LinuxInputCodec.KEY_LEFTMETA,
                            LinuxInputCodec.KEY_SPACE,
                        )
                    },
                )
            },
        )
        card.addView(
            hudLabel,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        return card
    }

    private fun buildOptionRow(title: String, populate: (LinearLayout) -> Unit): LinearLayout {
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(4), 0, dp(4))
        }
        val label = TextView(context).apply {
            text = title
            setTextColor(palette.ink)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            minWidth = dp(76)
        }
        row.addView(label)
        populate(row)
        return row
    }

    private fun buildExtraKeysBar(): HorizontalScrollView {
        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val keys = listOf(
            Triple("Esc", LinuxInputCodec.KEY_ESC, false),
            Triple("Tab", LinuxInputCodec.KEY_TAB, false),
            Triple("Ctrl", LinuxInputCodec.KEY_LEFTCTRL, true),
            Triple("Alt", LinuxInputCodec.KEY_LEFTALT, true),
            Triple("Super", LinuxInputCodec.KEY_LEFTMETA, true),
            Triple("←", LinuxInputCodec.KEY_LEFT, false),
            Triple("↑", LinuxInputCodec.KEY_UP, false),
            Triple("↓", LinuxInputCodec.KEY_DOWN, false),
            Triple("→", LinuxInputCodec.KEY_RIGHT, false),
            Triple("Home", LinuxInputCodec.KEY_HOME, false),
            Triple("End", LinuxInputCodec.KEY_END, false),
            Triple("PgUp", LinuxInputCodec.KEY_PAGEUP, false),
            Triple("PgDn", LinuxInputCodec.KEY_PAGEDOWN, false),
        )
        for ((label, code, sticky) in keys) {
            val btn = buildActionButton(label) {
                if (sticky) {
                    val active = callbacks.onToggleStickyModifier(code)
                    stickyButtons[code]?.let { styleChip(it, active) }
                } else {
                    callbacks.onSendKeyTap(code)
                    stickyButtons.values.forEach { styleChip(it, active = false) }
                }
            }
            if (sticky) stickyButtons[code] = btn
            row.addView(btn)
            row.addView(spacer(6))
        }
        return HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            setBackgroundColor(palette.cardBg)
            elevation = 8f * density
            addView(row)
        }
    }

    private fun updateTouchModeButton(mode: DisplayInputBridge.TouchMode) {
        val pad = mode == DisplayInputBridge.TouchMode.TOUCHPAD
        touchButton.setText(if (pad) R.string.display_mode_pad else R.string.display_mode_touch)
        styleChip(touchButton, active = pad)
    }

    private fun updateScaleHighlight(selected: Float) {
        scaleButtons.forEach { (k, v) -> styleChip(v, active = k == selected) }
    }

    private fun updateSensitivityHighlight(selected: Float) {
        sensitivityButtons.forEach { (k, v) -> styleChip(v, active = k == selected) }
    }

    private fun updateOrientationHighlight(selected: OrientationMode) {
        orientationButtons.forEach { (k, v) -> styleChip(v, active = k == selected) }
    }

    private fun styleChip(view: TextView, active: Boolean) {
        view.setTextColor(if (active) palette.onPrimary else palette.ink)
        view.background = solidPill(
            fill = if (active) palette.primary else palette.chipBg,
            stroke = if (active) palette.primary else palette.border,
            radiusDp = 999f,
        )
    }

    private fun solidPill(fill: Int, stroke: Int, radiusDp: Float): GradientDrawable =
        GradientDrawable().apply {
            setColor(fill)
            setStroke(density.roundToInt().coerceAtLeast(1), stroke)
            cornerRadius = radiusDp * density
        }

    private fun spacer(widthDp: Int): View = View(context).apply {
        layoutParams = LinearLayout.LayoutParams(dp(widthDp), 1)
    }

    private fun dp(value: Int): Int = (value * density).roundToInt()

    private fun buildPalette(dark: Boolean, oled: Boolean): Palette = when {
        oled -> Palette(
            canvasBackdrop = Color.BLACK,
            connectingBg = Color.BLACK,
            cardBg = 0xFF121212.toInt(),
            chipBg = 0xFF1F1F1F.toInt(),
            border = 0x24FAD2E8,
            ink = 0xFFFBECEF.toInt(),
            muted = 0xFFD7B6C7.toInt(),
            primary = 0xFFFB639B.toInt(),
            onPrimary = Color.BLACK,
        )

        dark -> Palette(
            canvasBackdrop = 0xFF140F19.toInt(),
            connectingBg = 0xFF241B2B.toInt(),
            cardBg = 0xFF2E2336.toInt(),
            chipBg = 0xFF3A2D44.toInt(),
            border = 0x24FAD2E8,
            ink = 0xFFFBECEF.toInt(),
            muted = 0xFFD7B6C7.toInt(),
            primary = 0xFFFB639B.toInt(),
            onPrimary = 0xFF241B2B.toInt(),
        )

        else -> Palette(
            canvasBackdrop = 0xFF18121E.toInt(),
            connectingBg = 0xFFFBECEF.toInt(),
            cardBg = 0xFFFFF8FA.toInt(),
            chipBg = 0xFFF7E4EC.toInt(),
            border = 0xFFECC5D4.toInt(),
            ink = 0xFF61354E.toInt(),
            muted = 0xFF723B5C.toInt(),
            primary = 0xFFC2185B.toInt(),
            onPrimary = Color.WHITE,
        )
    }
}
