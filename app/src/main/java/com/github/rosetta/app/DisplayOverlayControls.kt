package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Typeface
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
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
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Solid, zero-blur mobile remote-desktop overlay for [DisplayActivity]:
 * 2D edge-snapping floating orb, scroll-safe top action dock, zoom reset badge,
 * optional thumb mouse buttons, IME-synced extra keys bar, and scrollable settings sheet.
 */
internal class DisplayOverlayControls(
    private val context: Context,
    dark: Boolean,
    oled: Boolean,
    private val callbacks: Callbacks,
) {
    interface Callbacks {
        fun onCycleTouchMode(): DisplayInputBridge.TouchMode
        fun onTouchModeSelected(mode: DisplayInputBridge.TouchMode)
        fun onToggleMouseButtons(): Boolean
        fun onMouseButton(evdevButton: Int, pressed: Boolean)
        fun onToggleDragLock(): Boolean
        fun onToggleKeyboard(show: Boolean)
        fun onScaleSelected(scaleChoice: Float)
        fun onSensitivitySelected(sensitivity: Float)
        fun onToggleNaturalScroll(): Boolean
        fun onOrientationSelected(mode: DisplayPreferences.OrientationMode)
        fun onResetZoom()
        fun onSendKeyTap(evdevCode: Int)
        fun onToggleStickyModifier(evdevCode: Int): Boolean
        fun onSendCombo(vararg evdevCodes: Int)
        fun onOrbPositionChanged(onRight: Boolean, yFraction: Float)
        fun onClose()
    }

    private val density = context.resources.displayMetrics.density
    private val palette = DisplayPalette.forTheme(dark, oled)

    val root: FrameLayout = FrameLayout(context).apply {
        clipChildren = false
        clipToPadding = false
    }
    val canvasColor: Int get() = palette.canvasBackdrop

    private val connectingBackdrop: FrameLayout
    private val connectingText: TextView
    private val floatingOrb: DisplayFloatingOrb
    private val zoomResetBadge: TextView
    private val expandedDockWrap: FrameLayout
    private val modeButton: TextView
    private val mouseDockButton: TextView
    private val keyboardButton: TextView
    private val settingsButton: TextView
    private val mouseButtonsDock: LinearLayout
    private val dragLockButton: TextView
    private val extraKeysBar: DisplayExtraKeysBar
    private val settingsSheet: DisplaySettingsSheet

    private var expanded = false
    private var keyboardOpen = false
    private var mouseButtonsEnabled = false
    private var lastImeVisible = false
    private var cutoutInsets = Insets.NONE
    private var imeBottomPx = 0
    private var currentZoom = 1.0f
    private var currentScale = 2.0f
    private var lastState = DisplayState()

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

        floatingOrb = DisplayFloatingOrb(
            context = context,
            palette = palette,
            onTap = { expandDock() },
            onPositionSettled = callbacks::onOrbPositionChanged,
        )
        root.addView(
            floatingOrb,
            FrameLayout.LayoutParams(
                floatingOrb.sizePx,
                floatingOrb.sizePx,
                Gravity.TOP or Gravity.START,
            ),
        )

        zoomResetBadge = buildZoomResetBadge()
        root.addView(
            zoomResetBadge,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL,
            ),
        )

        modeButton = buildChip(context.getString(R.string.display_mode_pad)) {
            updateTouchMode(callbacks.onCycleTouchMode())
        }
        mouseDockButton = buildChip(context.getString(R.string.display_mouse_dock_short)) {
            setMouseButtonsVisible(callbacks.onToggleMouseButtons())
        }
        keyboardButton = buildChip(context.getString(R.string.display_keys)) {
            val next = !keyboardOpen
            setKeyboardVisible(next)
            callbacks.onToggleKeyboard(next)
        }
        settingsButton = buildChip(context.getString(R.string.display_settings)) {
            openSettings()
        }
        expandedDockWrap = buildExpandedDock()
        root.addView(
            expandedDockWrap,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL,
            ),
        )

        dragLockButton = buildChip(context.getString(R.string.display_mouse_drag)) {
            updateDragLock(callbacks.onToggleDragLock())
        }
        mouseButtonsDock = buildMouseButtonsDock()
        root.addView(
            mouseButtonsDock,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.START,
            ),
        )

        extraKeysBar = DisplayExtraKeysBar(
            context = context,
            palette = palette,
            onSendKeyTap = callbacks::onSendKeyTap,
            onToggleStickyModifier = callbacks::onToggleStickyModifier,
            onSendCombo = { codes -> callbacks.onSendCombo(*codes) },
        )
        root.addView(
            extraKeysBar.view,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            ),
        )

        settingsSheet = DisplaySettingsSheet(
            context = context,
            palette = palette,
            callbacks = createSheetCallbacks(),
        )
        root.addView(
            settingsSheet.root,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        root.addOnLayoutChangeListener { _, l, t, r, b, oldL, oldT, oldR, oldB ->
            if ((r - l) != (oldR - oldL) || (b - t) != (oldB - oldT)) {
                relayoutAllChildren()
            }
        }
    }

    fun applyInitialPreferences(prefs: DisplayPreferences, resolvedScale: Float) {
        currentScale = resolvedScale
        floatingOrb.configurePosition(prefs.orbOnRight, prefs.orbYFraction)
        updateTouchMode(prefs.touchMode)
        setMouseButtonsVisible(prefs.showMouseButtons)
        settingsSheet.syncState(
            scaleChoice = prefs.scaleChoice,
            touchMode = prefs.touchMode,
            sensitivity = prefs.sensitivity,
            naturalScroll = prefs.naturalScroll,
            showMouseButtons = prefs.showMouseButtons,
            orientation = prefs.orientation,
            zoom = currentZoom,
        )
        refreshStatusLabels()
    }

    fun syncPreferences(prefs: DisplayPreferences, resolvedScale: Float) {
        currentScale = resolvedScale
        updateTouchMode(prefs.touchMode)
        setMouseButtonsVisible(prefs.showMouseButtons)
        settingsSheet.syncState(
            scaleChoice = prefs.scaleChoice,
            touchMode = prefs.touchMode,
            sensitivity = prefs.sensitivity,
            naturalScroll = prefs.naturalScroll,
            showMouseButtons = prefs.showMouseButtons,
            orientation = prefs.orientation,
            zoom = currentZoom,
        )
        refreshStatusLabels()
    }

    fun updateInsets(cutout: Insets, imeBottom: Int, imeVisible: Boolean) {
        cutoutInsets = cutout
        imeBottomPx = imeBottom.coerceAtLeast(0)
        if (lastImeVisible && !imeVisible && keyboardOpen) {
            setKeyboardVisible(false)
        } else if (imeVisible && !keyboardOpen) {
            setKeyboardVisible(true)
        }
        lastImeVisible = imeVisible
        relayoutAllChildren()
    }

    fun setConnecting(connecting: Boolean, detail: String? = null) {
        connectingBackdrop.isVisible = connecting
        if (detail != null) {
            connectingText.text = detail
        }
    }

    fun updateState(state: DisplayState) {
        lastState = state
        refreshStatusLabels()
        if (state.connected && state.surfaceAttached) {
            connectingBackdrop.isVisible = false
        } else if (!state.connected) {
            connectingText.setText(R.string.display_connecting)
            connectingBackdrop.isVisible = true
        }
    }

    fun updateZoom(zoom: Float) {
        currentZoom = zoom
        val zoomed = zoom > 1.02f
        zoomResetBadge.isVisible = zoomed && !expanded && !settingsSheet.isOpen
        if (zoomed) {
            val pct = String.format(Locale.US, "%.1f×", zoom)
            zoomResetBadge.text = context.getString(R.string.display_zoom_badge, pct)
        }
        relayoutTopItems()
    }

    fun updateDragLock(locked: Boolean) {
        palette.styleChip(dragLockButton, density, active = locked)
    }

    fun setKeyboardVisible(visible: Boolean) {
        keyboardOpen = visible
        extraKeysBar.isVisible = visible
        palette.styleChip(keyboardButton, density, active = visible)
        relayoutBottomItems()
    }

    fun toggleKeyboardFromGesture() {
        val next = !keyboardOpen
        setKeyboardVisible(next)
        callbacks.onToggleKeyboard(next)
    }

    fun refreshStickyModifiers(isActive: (Int) -> Boolean) =
        extraKeysBar.refreshStickyModifiers(isActive)

    fun collapseOverlayIfOpen(): Boolean {
        if (settingsSheet.isOpen) {
            settingsSheet.isOpen = false
            palette.styleChip(settingsButton, density, active = false)
            updateZoom(currentZoom)
            return true
        }
        if (expanded) {
            collapseDock()
            return true
        }
        return false
    }

    private fun expandDock() {
        expanded = true
        floatingOrb.isVisible = false
        expandedDockWrap.isVisible = true
        zoomResetBadge.isVisible = false
        relayoutTopItems()
    }

    private fun collapseDock() {
        expanded = false
        settingsSheet.isOpen = false
        expandedDockWrap.isVisible = false
        palette.styleChip(settingsButton, density, active = false)
        floatingOrb.isVisible = true
        floatingOrb.wakeUp()
        updateZoom(currentZoom)
    }

    private fun openSettings() {
        settingsSheet.isOpen = true
        palette.styleChip(settingsButton, density, active = true)
        zoomResetBadge.isVisible = false
        settingsSheet.updateLayoutBounds(root.width, root.height, effectiveSafeInsets())
    }

    private fun updateTouchMode(mode: DisplayInputBridge.TouchMode) {
        val textRes = when (mode) {
            DisplayInputBridge.TouchMode.TOUCHPAD -> R.string.display_mode_pad
            DisplayInputBridge.TouchMode.TOUCH_POINTER -> R.string.display_mode_pointer
            DisplayInputBridge.TouchMode.MULTITOUCH -> R.string.display_mode_multitouch
        }
        modeButton.setText(textRes)
        palette.styleChip(
            modeButton,
            density,
            active =
                mode == DisplayInputBridge.TouchMode.TOUCHPAD,
        )
    }

    private fun setMouseButtonsVisible(visible: Boolean) {
        mouseButtonsEnabled = visible
        palette.styleChip(mouseDockButton, density, active = visible)
        relayoutBottomItems()
    }

    private fun refreshStatusLabels() {
        val hz = if (lastState.refreshMhz > 0) (lastState.refreshMhz / 1000) else 60
        val logicalW = (lastState.width / currentScale.coerceAtLeast(1f)).roundToInt()
        val logicalH = (lastState.height / currentScale.coerceAtLeast(1f)).roundToInt()
        val statusText = if (logicalW > 0 && logicalH > 0) {
            val scaleStr = String.format(Locale.US, "%.1fx", currentScale)
            context.getString(R.string.display_status_logical, logicalW, logicalH, scaleStr, hz)
        } else {
            context.getString(R.string.display_status_hz, hz)
        }
        val renderer = lastState.gpuRenderer.ifBlank { "GPU" }
        val hudText = if (lastState.pointerLocked) {
            context.getString(R.string.display_hud_locked_format, renderer)
        } else {
            context.getString(R.string.display_hud_format, renderer)
        }
        settingsSheet.updateStatus(statusText, hudText)
    }

    private fun effectiveSafeInsets(): Insets = Insets.of(
        cutoutInsets.left,
        cutoutInsets.top,
        cutoutInsets.right,
        maxOf(cutoutInsets.bottom, imeBottomPx),
    )

    private fun relayoutAllChildren() {
        val w = root.width
        val h = root.height
        if (w <= 0 || h <= 0) return
        floatingOrb.updateBounds(w, h, effectiveSafeInsets())
        relayoutTopItems()
        relayoutBottomItems()
        settingsSheet.updateLayoutBounds(w, h, effectiveSafeInsets())
    }

    private fun relayoutTopItems() {
        val topMargin = cutoutInsets.top + dp(8)
        val badgeLp = zoomResetBadge.layoutParams as FrameLayout.LayoutParams
        if (badgeLp.topMargin != topMargin) {
            badgeLp.topMargin = topMargin
            zoomResetBadge.layoutParams = badgeLp
        }

        val dockLp = expandedDockWrap.layoutParams as FrameLayout.LayoutParams
        val horizPad = dp(8)
        val leftMargin = cutoutInsets.left + horizPad
        val rightMargin = cutoutInsets.right + horizPad
        if (dockLp.topMargin != topMargin ||
            dockLp.leftMargin != leftMargin ||
            dockLp.rightMargin != rightMargin
        ) {
            dockLp.topMargin = topMargin
            dockLp.leftMargin = leftMargin
            dockLp.rightMargin = rightMargin
            expandedDockWrap.layoutParams = dockLp
        }
    }

    private fun relayoutBottomItems() {
        extraKeysBar.view.setPadding(
            cutoutInsets.left + dp(8),
            dp(6),
            cutoutInsets.right + dp(8),
            dp(6),
        )
        val extraLp = extraKeysBar.view.layoutParams as FrameLayout.LayoutParams
        val extraBottom = if (imeBottomPx > 0) imeBottomPx else cutoutInsets.bottom
        if (extraLp.bottomMargin != extraBottom) {
            extraLp.bottomMargin = extraBottom
            extraKeysBar.view.layoutParams = extraLp
        }

        val imeActive = keyboardOpen || imeBottomPx > 0
        mouseButtonsDock.isVisible = mouseButtonsEnabled && !imeActive
        val mouseLp = mouseButtonsDock.layoutParams as FrameLayout.LayoutParams
        val mouseBottom = cutoutInsets.bottom + dp(48)
        val mouseLeft = cutoutInsets.left + dp(12)
        if (mouseLp.bottomMargin != mouseBottom || mouseLp.leftMargin != mouseLeft) {
            mouseLp.bottomMargin = mouseBottom
            mouseLp.leftMargin = mouseLeft
            mouseButtonsDock.layoutParams = mouseLp
        }
    }

    private fun buildConnectingText(): TextView = TextView(context).apply {
        setText(R.string.display_connecting)
        setTextColor(palette.ink)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
        typeface = Typeface.DEFAULT_BOLD
        gravity = Gravity.CENTER
    }

    private fun buildZoomResetBadge(): TextView = TextView(context).apply {
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
        typeface = Typeface.DEFAULT_BOLD
        setPadding(dp(12), dp(6), dp(12), dp(6))
        elevation = 8f * density
        palette.styleChip(this, density, active = true)
        isVisible = false
        setOnClickListener { callbacks.onResetZoom() }
    }

    private fun buildExpandedDock(): FrameLayout {
        val collapseBtn = buildChip(context.getString(R.string.display_collapse)) {
            collapseDock()
        }
        val closeBtn = buildChip(context.getString(R.string.display_close)) {
            callbacks.onClose()
        }.also { palette.styleDangerChip(it, density) }

        val row = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(modeButton)
            addView(spacer(5))
            addView(mouseDockButton)
            addView(spacer(5))
            addView(keyboardButton)
            addView(spacer(5))
            addView(settingsButton)
            addView(spacer(5))
            addView(collapseBtn)
            addView(spacer(5))
            addView(closeBtn)
        }
        val scroller = HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            addView(row)
        }
        return FrameLayout(context).apply {
            background = palette.pillDrawable(density, palette.cardBg, palette.border, 999f)
            elevation = 8f * density
            setPadding(dp(8), dp(5), dp(8), dp(5))
            isVisible = false
            addView(scroller)
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun buildMouseButtonsDock(): LinearLayout {
        val leftBtn = buildHoldMouseButton(
            context.getString(R.string.display_mouse_left),
            LinuxInputCodec.BTN_LEFT,
        )
        val rightBtn = buildHoldMouseButton(
            context.getString(R.string.display_mouse_right),
            LinuxInputCodec.BTN_RIGHT,
        )
        return LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = palette.pillDrawable(density, palette.cardBg, palette.border, 999f)
            elevation = 8f * density
            setPadding(dp(8), dp(5), dp(8), dp(5))
            isVisible = false
            addView(leftBtn)
            addView(spacer(6))
            addView(dragLockButton)
            addView(spacer(6))
            addView(rightBtn)
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun buildHoldMouseButton(label: String, evdevButton: Int): TextView =
        TextView(context).apply {
            text = label
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(14), dp(8), dp(14), dp(8))
            palette.styleChip(this, density, active = false)
            setOnTouchListener { v, event ->
                when (event.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        palette.styleChip(this, density, active = true)
                        v.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                        callbacks.onMouseButton(evdevButton, true)
                        true
                    }

                    MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                        palette.styleChip(this, density, active = false)
                        callbacks.onMouseButton(evdevButton, false)
                        true
                    }

                    else -> true
                }
            }
        }

    private fun createSheetCallbacks() = object : DisplaySettingsSheet.Callbacks {
        override fun onScaleSelected(scaleChoice: Float) = callbacks.onScaleSelected(scaleChoice)

        override fun onTouchModeSelected(mode: DisplayInputBridge.TouchMode) {
            updateTouchMode(mode)
            callbacks.onTouchModeSelected(mode)
        }

        override fun onToggleMouseButtons(): Boolean {
            val shown = callbacks.onToggleMouseButtons()
            setMouseButtonsVisible(shown)
            return shown
        }

        override fun onSensitivitySelected(sensitivity: Float) =
            callbacks.onSensitivitySelected(sensitivity)

        override fun onToggleNaturalScroll(): Boolean = callbacks.onToggleNaturalScroll()

        override fun onOrientationSelected(mode: DisplayPreferences.OrientationMode) =
            callbacks.onOrientationSelected(mode)

        override fun onResetZoom() {
            callbacks.onResetZoom()
            settingsSheet.isOpen = false
            palette.styleChip(settingsButton, density, active = false)
        }

        override fun onSendCombo(vararg evdevCodes: Int) = callbacks.onSendCombo(*evdevCodes)

        override fun onDismiss() {
            settingsSheet.isOpen = false
            palette.styleChip(settingsButton, density, active = false)
            updateZoom(currentZoom)
        }
    }

    private fun buildChip(label: String, onClick: () -> Unit): TextView = TextView(context).apply {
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
}
