package com.github.rosetta.app

import androidx.compose.runtime.Immutable
import androidx.core.graphics.Insets
import com.github.rosetta.displaysys.DisplayInputBridge
import com.github.rosetta.displaysys.DisplayState

/** Unidirectional UI state and action contract for [DisplayActivity]'s Compose remote overlay. */
@Immutable
internal data class DisplayUiState(
    val containerName: String = "",
    val displayState: DisplayState = DisplayState(),
    val hasAttachedOnce: Boolean = false,
    val unavailable: Boolean = false,
    val activePanel: ActivePanel = ActivePanel.NONE,
    val touchMode: DisplayInputBridge.TouchMode = DisplayInputBridge.TouchMode.TOUCHPAD,
    val scaleChoice: Float = DisplayPreferences.SCALE_AUTO,
    val resolvedScale: Float = 2.0f,
    val sensitivity: Float = 1.0f,
    val naturalScroll: Boolean = true,
    val showVirtualMouse: Boolean = false,
    val autoShowKeyboard: Boolean = false,
    val edgePeekHandle: Boolean = true,
    val orientation: DisplayPreferences.OrientationMode = DisplayPreferences.OrientationMode.AUTO,
    val orbOnRight: Boolean = true,
    val orbYFraction: Float = 0.38f,
    val mousePodXFraction: Float = 0.05f,
    val mousePodYFraction: Float = 0.85f,
    val zoom: Float = 1.0f,
    val dragLocked: Boolean = false,
    val keyboardOpen: Boolean = false,
    val stickyModifiers: Set<Int> = emptySet(),
    val cutoutInsets: Insets = Insets.NONE,
    val imeBottomPx: Int = 0,
    val imeVisible: Boolean = false,
    val toast: ToastMessage? = null,
    val touchVisual: TouchVisualEvent? = null,
) {
    enum class ActivePanel { NONE, HUB, SHORTCUTS, SETTINGS }

    @Immutable
    data class ToastMessage(val id: Long, val text: String)

    @Immutable
    data class TouchVisualEvent(
        val id: Long,
        val kind: DisplayInputBridge.TouchVisual,
        val x: Float,
        val y: Float,
    )

    interface Actions {
        fun onOpenPanel(panel: ActivePanel)
        fun onSelectTouchMode(mode: DisplayInputBridge.TouchMode)
        fun onToggleKeyboard()
        fun onHideKeyboard()
        fun onToggleVirtualMouse()
        fun onSetVirtualMouse(enabled: Boolean)
        fun onCycleOrientation()
        fun onSelectOrientation(mode: DisplayPreferences.OrientationMode)
        fun onToggleQuickZoom()
        fun onSetZoom(zoom: Float)
        fun onResetZoom()
        fun onToggleDragLock()
        fun onReleaseDragLock()
        fun onPasteClipboard()
        fun onSelectScale(scaleChoice: Float)
        fun onSetSensitivity(sensitivity: Float)
        fun onSetNaturalScroll(enabled: Boolean)
        fun onSetAutoShowKeyboard(enabled: Boolean)
        fun onSetEdgePeekHandle(enabled: Boolean)
        fun onMouseButton(evdevButton: Int, pressed: Boolean)
        fun onVirtualScroll(deltaVHiRes: Int)
        fun onSendKeyTap(evdevCode: Int)
        fun onToggleStickyModifier(evdevCode: Int)
        fun onSendCombo(vararg evdevCodes: Int)
        fun onOrbPositionChanged(onRight: Boolean, yFraction: Float)
        fun onMousePodPositionChanged(xFraction: Float, yFraction: Float)
        fun onRetryConnect()
        fun onExit()
    }

    val isConnectedAndReady: Boolean
        get() = !unavailable &&
            displayState.connected &&
            (displayState.surfaceAttached || hasAttachedOnce)

    val effectiveSafeInsets: Insets
        get() = Insets.of(
            cutoutInsets.left,
            cutoutInsets.top,
            cutoutInsets.right,
            maxOf(cutoutInsets.bottom, imeBottomPx),
        )
}
