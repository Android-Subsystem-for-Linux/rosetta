package com.github.asl.sys.graphics.client

import android.view.Display
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ExternalDisplayPolicyTest {
    private fun mode(id: Int, w: Int, h: Int, hz: Float = 60f) =
        ExternalDisplayPolicy.DisplayModeCandidate(
            modeId = id,
            width = w,
            height = h,
            refreshHz = hz,
        )

    private fun candidate(
        id: Int,
        name: String = "HDMI Monitor",
        flags: Int = Display.FLAG_PRESENTATION,
        isValid: Boolean = true,
        w: Int = 1920,
        h: Int = 1080,
        hz: Float = 60f,
        isBuiltIn: Boolean = false,
    ): ExternalDisplayPolicy.DisplayCandidate = ExternalDisplayPolicy.DisplayCandidate(
        displayId = id,
        name = name,
        flags = flags,
        isValid = isValid,
        currentMode = mode(1, w, h, hz),
        isBuiltIn = isBuiltIn,
    )

    @Test
    fun filtersIneligibleAndAllowsRealOrSimulatedDisplays() {
        assertTrue(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2),
                activityDisplayId = 0,
            ),
        )
        assertTrue(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 3, name = "Overlay #1", w = 1280, h = 720),
                activityDisplayId = 0,
            ),
        )
        assertTrue(ExternalDisplayPolicy.isSimulatedDisplay("overlay #12"))
        assertFalse(ExternalDisplayPolicy.isSimulatedDisplay("Dell U2723QE"))

        val rejected = listOf(
            candidate(id = 2, isValid = false) to 0,
            candidate(id = 2) to 2,
            candidate(id = 2, flags = 0) to 0,
            candidate(id = 2, flags = Display.FLAG_PRESENTATION or Display.FLAG_PRIVATE) to 0,
            candidate(id = 2, isBuiltIn = true) to 0,
            candidate(id = 2, w = 239, h = 480) to 0,
            candidate(id = 2, w = 480, h = 239) to 0,
            candidate(id = 2, name = "Scrcpy-Display-1") to 0,
        )
        for ((disp, activityId) in rejected) {
            assertFalse(
                "Expected rejected: $disp (activity=$activityId)",
                ExternalDisplayPolicy.isEligibleExternalDisplay(
                    disp,
                    activityDisplayId = activityId,
                ),
            )
        }
    }

    @Test
    fun ranksRealOverSimulatedLandscapeOverPortraitRefreshOverResolution() {
        val simulated4k120 = candidate(id = 2, name = "Overlay #1", w = 3840, h = 2160, hz = 120f)
        val realPortrait60 = candidate(id = 3, name = "Portrait HDMI", w = 1080, h = 1920, hz = 60f)
        val realLand1080p60 = candidate(id = 4, name = "Monitor A", w = 1920, h = 1080, hz = 60f)
        val realLand4k60 = candidate(id = 5, name = "Monitor B", w = 3840, h = 2160, hz = 60f)
        val realLand1080p120 = candidate(id = 6, name = "Monitor C", w = 1920, h = 1080, hz = 120f)

        assertEquals(
            3,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(simulated4k120, realPortrait60),
                activityDisplayId = 0,
            )?.displayId,
        )
        assertEquals(
            4,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realPortrait60, realLand1080p60),
                activityDisplayId = 0,
            )?.displayId,
        )
        assertEquals(
            5,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realLand1080p60, realLand4k60),
                activityDisplayId = 0,
            )?.displayId,
        )
        assertEquals(
            6,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realLand4k60, realLand1080p120),
                activityDisplayId = 0,
            )?.displayId,
        )

        val picked = ExternalDisplayPolicy.selectBestExternalDisplay(
            listOf(simulated4k120),
            activityDisplayId = 0,
        )
        assertNotNull(picked)
        assertEquals(2, picked?.displayId)
        assertTrue(picked?.toDisplayInfo()?.isSimulated == true)

        assertNull(
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(
                    candidate(id = 0),
                    candidate(id = 1, isBuiltIn = true),
                    candidate(id = 2, name = "scrcpy"),
                ),
                activityDisplayId = 0,
            ),
        )
    }

    @Test
    fun resolutionPresetsPreserveAspectRatioAndNeverUpscale() {
        val cases = listOf(
            Triple(3840 to 2160, DisplayClient.ExternalResolutionPreset.AUTO, 1920 to 1080),
            Triple(3840 to 2160, DisplayClient.ExternalResolutionPreset.FIT_1440P, 2560 to 1440),
            Triple(3840 to 2160, DisplayClient.ExternalResolutionPreset.FIT_720P, 1280 to 720),
            Triple(3840 to 2160, DisplayClient.ExternalResolutionPreset.NATIVE_2X, 3840 to 2160),
            Triple(2560 to 1600, DisplayClient.ExternalResolutionPreset.FIT_1080P, 1728 to 1080),
            Triple(3440 to 1440, DisplayClient.ExternalResolutionPreset.FIT_1080P, 1920 to 804),
            Triple(2160 to 3840, DisplayClient.ExternalResolutionPreset.FIT_1080P, 1080 to 1920),
            Triple(1280 to 720, DisplayClient.ExternalResolutionPreset.FIT_1080P, 1280 to 720),
        )
        for ((input, preset, expected) in cases) {
            assertEquals(
                expected,
                ExternalDisplayPolicy.computeKmsDimensions(input.first, input.second, preset),
            )
        }
        assertEquals(
            1.0f,
            ExternalDisplayPolicy.scaleForPreset(DisplayClient.ExternalResolutionPreset.AUTO),
            0.001f,
        )
        assertEquals(
            2.0f,
            ExternalDisplayPolicy.scaleForPreset(DisplayClient.ExternalResolutionPreset.NATIVE_2X),
            0.001f,
        )
    }

    @Test
    fun peakRefreshModeEscapes30Hz4kDockTrapAndRecoversNativeResolution() {
        val m4k30 = mode(1, 3840, 2160, 30.0f)
        val m1440p60 = mode(2, 2560, 1440, 60.0f)
        val m1080p60 = mode(3, 1920, 1080, 60.0f)
        val m1080p120 = mode(4, 1920, 1080, 120.0f)
        val m720p144 = mode(5, 1280, 720, 144.0f)
        val m4k60 = mode(6, 3840, 2160, 60.0f)

        // HDMI 1.4 dock: AUTO escapes 4K@30Hz to 1080p@60Hz.
        assertEquals(
            m1080p60.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m4k30,
                supportedModes = listOf(m4k30, m1080p60),
                preset = DisplayClient.ExternalResolutionPreset.AUTO,
            ).modeId,
        )
        // FIT_1080P prefers peak 120Hz; FIT_1440P picks 1440p@60Hz when available.
        assertEquals(
            m1080p120.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m4k30,
                supportedModes = listOf(m4k30, m1440p60, m1080p60, m1080p120),
                preset = DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ).modeId,
        )
        assertEquals(
            m1440p60.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m4k30,
                supportedModes = listOf(m4k30, m1440p60, m1080p60, m1080p120),
                preset = DisplayClient.ExternalResolutionPreset.FIT_1440P,
            ).modeId,
        )
        // FIT_1440P fallback (all high-Hz modes below 1440p) ranks resolution first: 1080p@120Hz > 720p@144Hz.
        assertEquals(
            m1080p120.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m4k30,
                supportedModes = listOf(m4k30, m1080p60, m1080p120, m720p144),
                preset = DisplayClient.ExternalResolutionPreset.FIT_1440P,
            ).modeId,
        )
        // NATIVE recovers highest-Hz native 4K even when currentMode was lowered to 1080p@120Hz.
        assertEquals(
            m4k60.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m1080p120,
                supportedModes = listOf(m4k30, m4k60, m1080p120),
                preset = DisplayClient.ExternalResolutionPreset.NATIVE_2X,
            ).modeId,
        )
    }

    @Test
    fun desktopAutoYieldEvaluatesAllFourSignalsAndExplicitModes() {
        val phoneSignals = ExternalDisplayPolicy.DesktopSignals(
            isDeskUiMode = false,
            hasPcFeature = false,
            activityDisplayId = Display.DEFAULT_DISPLAY,
            isInMultiWindowMode = false,
        )
        assertFalse(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.AUTO,
                phoneSignals,
            ),
        )
        for (desktopSignal in listOf(
            phoneSignals.copy(isDeskUiMode = true),
            phoneSignals.copy(hasPcFeature = true),
            phoneSignals.copy(activityDisplayId = 2),
            phoneSignals.copy(isInMultiWindowMode = true),
        )) {
            assertTrue(
                ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                    DisplayClient.ExternalDisplayMode.AUTO,
                    desktopSignal,
                ),
            )
        }
        assertFalse(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.FORCE_PRESENTATION,
                ExternalDisplayPolicy.DesktopSignals(true, true, 2, true),
            ),
        )
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.NATIVE_DESKTOP,
                phoneSignals,
            ),
        )
    }

    @Test
    fun sanitizesExternalAndPhonePhysicalDimensions() {
        // Standard 24-inch 1080p monitor (~92 DPI) passes through; bogus DPI falls back to 96 DPI.
        assertEquals(
            530 to 298,
            ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(1920, 1080, 92f, 92f, 160),
        )
        assertEquals(
            508 to 286,
            ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(1920, 1080, 1600f, Float.NaN, 420),
        )
        // Sub-5-inch bogus diagonal is clamped into [5, 120] in.
        val (wTiny, hTiny) =
            ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(800, 600, 300f, 300f, 300)
        val diagIn = kotlin.math.hypot(wTiny / 25.4, hTiny / 25.4)
        assertTrue("Expected diagonal in [5, 120] in, got $diagIn", diagIn in 5.0..120.0)

        // Phone DPI: normal passes, skewed single axis snaps, invalid falls back to densityDpi.
        val normal = ExternalDisplayPolicy.sanitizePhoneDpi(440f, 442f, densityDpi = 440)
        assertEquals(440f, normal.xdpi, 0.01f)
        assertEquals(442f, normal.ydpi, 0.01f)

        val skewed = ExternalDisplayPolicy.sanitizePhoneDpi(440f, 160f, densityDpi = 440)
        assertEquals(440f, skewed.xdpi, 0.01f)
        assertEquals(440f, skewed.ydpi, 0.01f)

        val bad = ExternalDisplayPolicy.sanitizePhoneDpi(Float.NaN, 1200f, densityDpi = 420)
        assertEquals(420f, bad.xdpi, 0.01f)
        assertEquals(420f, bad.ydpi, 0.01f)

        val oneBad = ExternalDisplayPolicy.sanitizePhoneDpi(0f, 395f, densityDpi = 400)
        assertEquals(395f, oneBad.xdpi, 0.01f)
        assertEquals(395f, oneBad.ydpi, 0.01f)

        assertEquals(
            69 to 152,
            ExternalDisplayPolicy.sanitizePhonePhysicalSizeMm(1080, 2400, 400f, 400f, 400),
        )
    }

    @Test
    fun resolveExternalPlanCombinesModeSelectionKmsScaleAndPhysicalSize() {
        val m4k30 = mode(1, 3840, 2160, 30f)
        val m4k60 = mode(2, 3840, 2160, 60f)
        val m1080p120 = mode(3, 1920, 1080, 120f)

        val initialPlan = ExternalDisplayPolicy.resolveExternalPlan(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m4k60),
            preset = DisplayClient.ExternalResolutionPreset.AUTO,
            rawXdpi = 163f,
            rawYdpi = 163f,
            densityDpi = 160,
        )
        assertEquals(m4k60.modeId, initialPlan.preferredModeId)
        assertEquals(3840 to 2160, initialPlan.surfaceWidth to initialPlan.surfaceHeight)
        assertEquals(1920 to 1080, initialPlan.kmsWidth to initialPlan.kmsHeight)
        assertEquals(60_000, initialPlan.refreshMhz)
        assertEquals(1.0f, initialPlan.scale, 0.001f)
        assertEquals(598 to 337, initialPlan.physWidthMm to initialPlan.physHeightMm)

        // Live-surface plan keeps actual currentMode refresh rate when dock ignores preferred mode.
        val livePlan = ExternalDisplayPolicy.resolveExternalPlan(
            currentMode = m4k60,
            supportedModes = listOf(m4k60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.FIT_1080P,
            rawXdpi = 163f,
            rawYdpi = 163f,
            densityDpi = 160,
            actualSurfaceWidth = 3840,
            actualSurfaceHeight = 2160,
        )
        assertEquals(m1080p120.modeId, livePlan.preferredModeId)
        assertEquals(60_000, livePlan.refreshMhz)
    }

    @Test
    fun refreshBucketHandlesNonFiniteAndTransitiveRounding() {
        fun bestId(vararg list: ExternalDisplayPolicy.DisplayCandidate): Int? =
            ExternalDisplayPolicy.selectBestExternalDisplay(list.toList(), 0)?.displayId

        val nan1080p = candidate(id = 2, name = "Mon A", w = 1920, h = 1080, hz = Float.NaN)
        val inf4k = candidate(
            id = 3,
            name = "Mon B",
            w = 3840,
            h = 2160,
            hz = Float.POSITIVE_INFINITY,
        )
        val ok60 = candidate(id = 4, name = "Mon C", w = 1920, h = 1080, hz = 60f)
        assertEquals(4, bestId(nan1080p, inf4k, ok60))
        assertEquals(3, bestId(nan1080p, inf4k))

        // 59.6 / 60.4 Hz share bucket 60 regardless of input order; 59.4 vs 60.6 Hz split buckets.
        val d596 = candidate(id = 5, name = "4K", w = 3840, h = 2160, hz = 59.6f)
        val d604 = candidate(id = 7, name = "1080p", w = 1920, h = 1080, hz = 60.4f)
        assertEquals(5, bestId(d596, d604))
        assertEquals(5, bestId(d604, d596))
        assertEquals(
            9,
            bestId(
                candidate(id = 8, name = "4K-59", w = 3840, h = 2160, hz = 59.4f),
                candidate(id = 9, name = "1080p-61", w = 1920, h = 1080, hz = 60.6f),
            ),
        )

        val m4k5994 = mode(1, 3840, 2160, 59.94f)
        val m1080p60 = mode(2, 1920, 1080, 60.0f)
        assertEquals(
            m4k5994.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = m1080p60,
                supportedModes = listOf(m1080p60, m4k5994),
                preset = DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ).modeId,
        )
        val nanMode = mode(9, 1920, 1080, Float.NaN)
        assertEquals(
            nanMode.modeId,
            ExternalDisplayPolicy.selectDisplayMode(
                currentMode = nanMode,
                supportedModes = emptyList(),
                preset = DisplayClient.ExternalResolutionPreset.AUTO,
            ).modeId,
        )
    }
}
