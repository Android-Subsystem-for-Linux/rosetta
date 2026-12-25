package com.github.asl.sys.graphics.client

import org.junit.Assert.assertEquals
import org.junit.Test

class DisplayEdgeTrackerTest {
    @Test
    fun guardBandHandlesInactiveAndNonCutoutEdges() {
        // Inactive edge has no guard.
        assertEquals(
            0,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 0,
                cutoutPx = 94,
                marginPx = 94,
                minPx = 77,
                maxPx = 88,
            ),
        )
        // Gesture bottom (44 px) floors to 28 dp (77 px) to cover taller OEM home stubs.
        assertEquals(
            77,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 44,
                cutoutPx = 0,
                marginPx = 0,
                minPx = 77,
                maxPx = 88,
            ),
        )
        // Hidden 3-button nav bar (130 px) caps at 32 dp (88 px) so edge content stays scrollable.
        assertEquals(
            88,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 130,
                cutoutPx = 0,
                marginPx = 0,
                minPx = 77,
                maxPx = 88,
            ),
        )
    }

    @Test
    fun guardBandPreservesOverhangPastCutoutBezelAndExtendMode() {
        // Portrait AVOID top: 127 px systemGestures extends 33 px past the 94 px cutout bezel.
        assertEquals(
            33,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 127,
                cutoutPx = 94,
                marginPx = 94,
                minPx = 77,
                maxPx = 88,
            ),
        )
        // Portrait EXTEND top: no surface margin, so guard covers cutout + 33 px overhang.
        assertEquals(
            127,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 127,
                cutoutPx = 94,
                marginPx = 0,
                minPx = 77,
                maxPx = 88,
            ),
        )
        // Cutout bezel wider than the gesture inset leaves nothing to guard inside the surface.
        assertEquals(
            0,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 66,
                cutoutPx = 94,
                marginPx = 94,
                minPx = 77,
                maxPx = 88,
            ),
        )
        // Shallow cutout smaller than the minimum guard still guards the remaining distance.
        assertEquals(
            47,
            DisplayEdgeTracker.guardBandPx(
                windowInsetPx = 44,
                cutoutPx = 30,
                marginPx = 30,
                minPx = 77,
                maxPx = 88,
            ),
        )
    }
}
