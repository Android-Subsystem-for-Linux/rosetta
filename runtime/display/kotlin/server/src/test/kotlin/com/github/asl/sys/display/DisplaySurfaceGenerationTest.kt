package com.github.asl.sys.display

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DisplaySurfaceGenerationTest {
    @Test
    fun detachBeforeLateAttachRecordsTombstoneAndRejectsStaleSurface() {
        val tracker = DisplayTrade.SurfaceGenerationTracker()

        // Detach arrives before async attach for generation 10.
        assertFalse(tracker.recordDetach(10L))
        // Late attach for generation 10 (or older) must be rejected so a destroyed ANativeWindow
        // can never be bound.
        assertFalse(tracker.canAttach(10L))
        assertFalse(tracker.canAttach(9L))

        // A newer generation 11 is allowed, then cleanly detached.
        assertTrue(tracker.canAttach(11L))
        tracker.markAttached(11L)
        assertTrue(tracker.recordDetach(11L))
        assertFalse(tracker.canAttach(11L))
    }

    @Test
    fun staleDetachDoesNotDetachNewerAttachedSurface() {
        val tracker = DisplayTrade.SurfaceGenerationTracker()

        assertTrue(tracker.canAttach(10L))
        tracker.markAttached(10L)
        assertTrue(tracker.canAttach(11L))
        tracker.markAttached(11L)

        // Late detach for generation 10 records tombstone 10 but leaves generation 11 attached.
        assertFalse(tracker.recordDetach(10L))
        assertFalse(tracker.canAttach(10L))
        assertTrue(tracker.recordDetach(11L))
    }
}
