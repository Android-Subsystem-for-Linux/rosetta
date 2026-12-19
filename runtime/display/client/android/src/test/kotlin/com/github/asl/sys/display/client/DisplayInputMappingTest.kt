package com.github.asl.sys.display.client

import com.github.asl.sys.display.client.DisplayInputClient.Companion.toNative
import com.github.asl.sys.display.client.DisplayInputClient.Companion.toPublic
import com.github.asl.sys.display.client.bindings.DisplayInputEvent as NativeEvent
import com.github.asl.sys.display.client.bindings.GestureFeedback as NativeGestureFeedback
import com.github.asl.sys.display.client.bindings.SafeInsets as NativeSafeInsets
import com.github.asl.sys.display.client.bindings.TouchMode as NativeTouchMode
import com.github.asl.sys.display.client.bindings.TouchVisual as NativeTouchVisual
import org.junit.Assert.assertEquals
import org.junit.Test

class DisplayInputMappingTest {
    @Test
    fun mapsAllTouchModesToNative() {
        assertEquals(NativeTouchMode.TOUCHPAD, TouchMode.TOUCHPAD.toNative())
        assertEquals(NativeTouchMode.TOUCH_POINTER, TouchMode.TOUCH_POINTER.toNative())
        assertEquals(NativeTouchMode.MULTITOUCH, TouchMode.MULTITOUCH.toNative())
        assertEquals(NativeTouchMode.entries.size, TouchMode.entries.size)
    }

    @Test
    fun mapsAllGestureFeedbackVariants() {
        assertEquals(GestureFeedback.RIGHT_CLICK, NativeGestureFeedback.RIGHT_CLICK.toPublic())
        assertEquals(GestureFeedback.DRAG_LOCK_ON, NativeGestureFeedback.DRAG_LOCK_ON.toPublic())
        assertEquals(GestureFeedback.DRAG_LOCK_OFF, NativeGestureFeedback.DRAG_LOCK_OFF.toPublic())
        assertEquals(
            GestureFeedback.THREE_FINGER_ACTION,
            NativeGestureFeedback.THREE_FINGER_ACTION.toPublic(),
        )
        assertEquals(NativeGestureFeedback.entries.size, GestureFeedback.entries.size)
    }

    @Test
    fun mapsAllTouchVisualVariants() {
        assertEquals(TouchVisual.TAP, NativeTouchVisual.TAP.toPublic())
        assertEquals(TouchVisual.RIGHT_CLICK, NativeTouchVisual.RIGHT_CLICK.toPublic())
        assertEquals(TouchVisual.LONG_PRESS_START, NativeTouchVisual.LONG_PRESS_START.toPublic())
        assertEquals(TouchVisual.LONG_PRESS_CANCEL, NativeTouchVisual.LONG_PRESS_CANCEL.toPublic())
        assertEquals(NativeTouchVisual.entries.size, TouchVisual.entries.size)
    }

    @Test
    fun mapsAllNativeEventsToPublicDomainTypes() {
        assertEquals(
            DisplayInputEvent.ViewportChanged(zoom = 2.0f, panX = 0.25f, panY = 0.4f),
            NativeEvent.ViewportChanged(zoom = 2.0f, panX = 0.25f, panY = 0.4f).toPublic(),
        )
        assertEquals(DisplayInputEvent.ThreeFingerTap, NativeEvent.ThreeFingerTap.toPublic())
        assertEquals(
            DisplayInputEvent.Gesture(GestureFeedback.RIGHT_CLICK),
            NativeEvent.GestureFeedback(NativeGestureFeedback.RIGHT_CLICK).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.Visual(TouchVisual.TAP, 120.5f, 240.25f),
            NativeEvent.TouchVisual(NativeTouchVisual.TAP, 120.5f, 240.25f).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.DragLockChanged(true),
            NativeEvent.DragLockChanged(true).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.StickyModifiersChanged(setOf(29, 56)),
            NativeEvent.StickyModifiersChanged(listOf(29, 56, 29)).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.OneShotRightClickChanged(true),
            NativeEvent.OneShotRightClickChanged(true).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.SafeInsetsChanged(
                SafeInsets(top = 80, bottom = 0, left = 12, right = 12),
            ),
            NativeEvent.SafeInsetsChanged(
                NativeSafeInsets(top = 80, bottom = 0, left = 12, right = 12),
            ).toPublic(),
        )
        assertEquals(
            DisplayInputEvent.SoftKeyboardVisibilityChanged(true),
            NativeEvent.SoftKeyboardVisibilityChanged(true).toPublic(),
        )
    }
}
