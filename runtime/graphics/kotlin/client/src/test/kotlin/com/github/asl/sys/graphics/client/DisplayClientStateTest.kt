package com.github.asl.sys.graphics.client

import com.github.asl.parcel.graphics.DisplayState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class DisplayClientStateTest {
    @Test
    fun hasAttachedOnceLatchesAcrossTransientSurfaceDetach() {
        val initial = DisplayClient.State()
        assertFalse(initial.isConnectedAndReady)

        val readyOnly = initial.withDisplayState(
            DisplayState(ready = true, surfaceAttached = false),
        )
        assertFalse(readyOnly.hasAttachedOnce)
        assertFalse(readyOnly.isConnectedAndReady)

        val attached = readyOnly.withDisplayState(
            DisplayState(ready = true, surfaceAttached = true),
        )
        assertTrue(attached.hasAttachedOnce)
        assertTrue(attached.isConnectedAndReady)

        val transientDetach = attached.withDisplayState(
            DisplayState(ready = true, surfaceAttached = false),
        )
        assertTrue(transientDetach.hasAttachedOnce)
        assertTrue(transientDetach.isConnectedAndReady)

        val disconnected = transientDetach.copy(
            unavailableReason = DisplayClient.UnavailableReason.DISCONNECTED,
        )
        assertTrue(disconnected.unavailable)
        assertFalse(disconnected.isConnectedAndReady)
    }

    @Test
    fun withImeVisibilityReconcilesSystemShowAndDismiss() {
        val closed = DisplayClient.State()
        assertSame(closed, closed.withImeVisibility(false))

        // Pending open request before system IME finishes showing stays open.
        val pendingOpen = closed.copy(keyboardOpen = true, imeVisible = false)
        assertSame(pendingOpen, pendingOpen.withImeVisibility(false))

        // System IME becomes visible -> synchronizes both flags.
        val shown = closed.withImeVisibility(true)
        assertTrue(shown.imeVisible)
        assertTrue(shown.keyboardOpen)
        assertSame(shown, shown.withImeVisibility(true))

        // System IME dismissed after having been visible -> clears keyboardOpen.
        val dismissed = shown.withImeVisibility(false)
        assertFalse(dismissed.imeVisible)
        assertFalse(dismissed.keyboardOpen)
    }

    @Test
    fun autoKeyboardActionRespondsOnlyToImeEdges() {
        val idle = DisplayClient.State(display = DisplayState(imeActive = false))
        val active = DisplayClient.State(display = DisplayState(imeActive = true))
        val activeDisplay = DisplayState(imeActive = true)
        val idleDisplay = DisplayState(imeActive = false)

        assertEquals(
            true,
            idle.autoKeyboardAction(
                next = activeDisplay,
                autoShowKeyboard = true,
                hasHardwareKeyboard = false,
            ),
        )
        assertNull(
            idle.autoKeyboardAction(
                next = activeDisplay,
                autoShowKeyboard = true,
                hasHardwareKeyboard = true,
            ),
        )
        assertNull(
            idle.autoKeyboardAction(
                next = activeDisplay,
                autoShowKeyboard = false,
                hasHardwareKeyboard = false,
            ),
        )
        assertNull(
            active.autoKeyboardAction(
                next = activeDisplay,
                autoShowKeyboard = true,
                hasHardwareKeyboard = false,
            ),
        )
        assertEquals(
            false,
            active.autoKeyboardAction(
                next = idleDisplay,
                autoShowKeyboard = true,
                hasHardwareKeyboard = true,
            ),
        )
        assertNull(
            active.autoKeyboardAction(
                next = idleDisplay,
                autoShowKeyboard = false,
                hasHardwareKeyboard = false,
            ),
        )
    }

    @Test
    fun externalDisplaySnapshotBannerVisibilityRespectsYieldProjectingAndDismissal() {
        val monitor = DisplayClient.ExternalDisplayInfo(
            displayId = 2,
            name = "External Monitor",
            width = 1920,
            height = 1080,
            refreshHz = 60f,
            isSimulated = false,
        )
        val empty = DisplayClient.ExternalDisplaySnapshot()
        assertFalse(empty.shouldShowBanner)

        val available = empty.copy(availableDisplay = monitor)
        assertTrue(available.shouldShowBanner)

        assertFalse(available.copy(isYieldedToDesktop = true).shouldShowBanner)
        assertFalse(available.copy(isProjecting = true, activeDisplay = monitor).shouldShowBanner)
        assertFalse(available.copy(bannerDismissedDisplayId = monitor.displayId).shouldShowBanner)
        assertTrue(available.copy(bannerDismissedDisplayId = 99).shouldShowBanner)
    }

    @Test
    fun stateTracksExternalProjectionAndPointerCaptureDefaults() {
        val initial = DisplayClient.State()
        assertFalse(initial.isProjectingExternal)
        assertFalse(initial.pointerCaptured)

        val projecting = initial.copy(isProjectingExternal = true, pointerCaptured = true)
        assertTrue(projecting.isProjectingExternal)
        assertTrue(projecting.pointerCaptured)
    }
}
