package com.github.asl.sys.display.client

/** Low-frequency viewport, gesture, inset, and keyboard events emitted by [DisplayInputClient]. */
sealed interface DisplayInputEvent {
    data class ViewportChanged(val zoom: Float, val panX: Float, val panY: Float) :
        DisplayInputEvent

    data object ThreeFingerTap : DisplayInputEvent

    data class Gesture(val feedback: GestureFeedback) : DisplayInputEvent

    data class Visual(val kind: TouchVisual, val x: Float, val y: Float) : DisplayInputEvent

    data class DragLockChanged(val locked: Boolean) : DisplayInputEvent

    data class StickyModifiersChanged(val codes: Set<Int>) : DisplayInputEvent

    data class OneShotRightClickChanged(val armed: Boolean) : DisplayInputEvent

    data class SafeInsetsChanged(val insets: SafeInsets) : DisplayInputEvent

    data class SoftKeyboardVisibilityChanged(val visible: Boolean) : DisplayInputEvent
}
