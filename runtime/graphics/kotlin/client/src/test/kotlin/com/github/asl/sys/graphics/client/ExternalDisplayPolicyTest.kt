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
        supported: List<ExternalDisplayPolicy.DisplayModeCandidate>? = null,
        isBuiltIn: Boolean = false,
    ): ExternalDisplayPolicy.DisplayCandidate {
        val current = mode(1, w, h, hz)
        return ExternalDisplayPolicy.DisplayCandidate(
            displayId = id,
            name = name,
            flags = flags,
            isValid = isValid,
            currentMode = current,
            supportedModes = supported ?: listOf(current),
            isBuiltIn = isBuiltIn,
        )
    }

    @Test
    fun filtersInvalidPrivateSameDisplayBuiltInSmallAndScrcpyDisplays() {
        val valid = candidate(id = 2)
        assertTrue(ExternalDisplayPolicy.isEligibleExternalDisplay(valid, activityDisplayId = 0))

        // Invalid display rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, isValid = false),
                activityDisplayId = 0,
            ),
        )
        // Same display as Activity rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2),
                activityDisplayId = 2,
            ),
        )
        // Missing FLAG_PRESENTATION rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, flags = 0),
                activityDisplayId = 0,
            ),
        )
        // FLAG_PRIVATE rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, flags = Display.FLAG_PRESENTATION or Display.FLAG_PRIVATE),
                activityDisplayId = 0,
            ),
        )
        // Built-in foldable cover screen rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, isBuiltIn = true),
                activityDisplayId = 0,
            ),
        )
        // Undersized (< 240 px) display rejected.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, w = 239, h = 480),
                activityDisplayId = 0,
            ),
        )
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, w = 480, h = 239),
                activityDisplayId = 0,
            ),
        )
        // scrcpy virtual displays rejected case-insensitively.
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, name = "scrcpy"),
                activityDisplayId = 0,
            ),
        )
        assertFalse(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 2, name = "Scrcpy-Display-1"),
                activityDisplayId = 0,
            ),
        )
        // Developer Overlay #N simulated display allowed.
        assertTrue(
            ExternalDisplayPolicy.isEligibleExternalDisplay(
                candidate(id = 3, name = "Overlay #1", w = 1280, h = 720),
                activityDisplayId = 0,
            ),
        )
        assertTrue(ExternalDisplayPolicy.isSimulatedDisplay("Overlay #1"))
        assertTrue(ExternalDisplayPolicy.isSimulatedDisplay("overlay #12"))
        assertFalse(ExternalDisplayPolicy.isSimulatedDisplay("Dell U2723QE"))
    }

    @Test
    fun ranksRealOverSimulatedLandscapeOverPortraitRefreshOverResolution() {
        val simulated4k120 = candidate(id = 2, name = "Overlay #1", w = 3840, h = 2160, hz = 120f)
        val realPortrait60 = candidate(id = 3, name = "Portrait HDMI", w = 1080, h = 1920, hz = 60f)
        val realLand1080p60 = candidate(id = 4, name = "Monitor A", w = 1920, h = 1080, hz = 60f)
        val realLand4k60 = candidate(id = 5, name = "Monitor B", w = 3840, h = 2160, hz = 60f)
        val realLand1080p120 = candidate(id = 6, name = "Monitor C", w = 1920, h = 1080, hz = 120f)

        // Real hardware beats simulated even if simulated has higher specs.
        assertEquals(
            3,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(simulated4k120, realPortrait60),
                activityDisplayId = 0,
            )?.displayId,
        )
        // Landscape beats portrait.
        assertEquals(
            4,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realPortrait60, realLand1080p60),
                activityDisplayId = 0,
            )?.displayId,
        )
        // Higher resolution wins at matching refresh rate.
        assertEquals(
            5,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realLand1080p60, realLand4k60),
                activityDisplayId = 0,
            )?.displayId,
        )
        // Higher refresh rate beats higher resolution.
        assertEquals(
            6,
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(realLand4k60, realLand1080p120),
                activityDisplayId = 0,
            )?.displayId,
        )
        // Only simulated displays available -> still selected.
        val picked = ExternalDisplayPolicy.selectBestExternalDisplay(
            listOf(simulated4k120),
            activityDisplayId = 0,
        )
        assertNotNull(picked)
        assertEquals(2, picked?.displayId)
        assertTrue(picked?.toDisplayInfo()?.isSimulated == true)

        // No eligible displays -> null.
        assertNull(
            ExternalDisplayPolicy.selectBestExternalDisplay(
                listOf(candidate(id = 0), candidate(id = 2, name = "scrcpy")),
                activityDisplayId = 0,
            ),
        )
    }

    @Test
    fun resolutionPresetsPreserveAspectRatioAndNeverUpscale() {
        // 4K 16:9 across all presets.
        assertEquals(
            1920 to 1080,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.AUTO,
            ),
        )
        assertEquals(
            1920 to 1080,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ),
        )
        assertEquals(
            2560 to 1440,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.FIT_1440P,
            ),
        )
        assertEquals(
            1280 to 720,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.FIT_720P,
            ),
        )
        assertEquals(
            3840 to 2160,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.NATIVE_1X,
            ),
        )
        assertEquals(
            3840 to 2160,
            ExternalDisplayPolicy.computeKmsDimensions(
                3840,
                2160,
                DisplayClient.ExternalResolutionPreset.NATIVE_2X,
            ),
        )

        // 16:10 WQXGA -> Fit 1080p preserves aspect ratio (1728x1080).
        assertEquals(
            1728 to 1080,
            ExternalDisplayPolicy.computeKmsDimensions(
                2560,
                1600,
                DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ),
        )
        // 21:9 UWQHD -> Fit 1080p preserves aspect ratio with even height (1920x804).
        assertEquals(
            1920 to 804,
            ExternalDisplayPolicy.computeKmsDimensions(
                3440,
                1440,
                DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ),
        )
        // Portrait 4K -> Fit 1080p maps to 1080x1920.
        assertEquals(
            1080 to 1920,
            ExternalDisplayPolicy.computeKmsDimensions(
                2160,
                3840,
                DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ),
        )
        // 1080p and 720p monitors stay native under AUTO / FIT_1080P (no upscaling).
        assertEquals(
            1920 to 1080,
            ExternalDisplayPolicy.computeKmsDimensions(
                1920,
                1080,
                DisplayClient.ExternalResolutionPreset.AUTO,
            ),
        )
        assertEquals(
            1280 to 720,
            ExternalDisplayPolicy.computeKmsDimensions(
                1280,
                720,
                DisplayClient.ExternalResolutionPreset.FIT_1080P,
            ),
        )

        // Preset scales.
        assertEquals(
            1.0f,
            ExternalDisplayPolicy.scaleForPreset(DisplayClient.ExternalResolutionPreset.AUTO),
            0.001f,
        )
        assertEquals(
            1.0f,
            ExternalDisplayPolicy.scaleForPreset(DisplayClient.ExternalResolutionPreset.NATIVE_1X),
            0.001f,
        )
        assertEquals(
            2.0f,
            ExternalDisplayPolicy.scaleForPreset(DisplayClient.ExternalResolutionPreset.NATIVE_2X),
            0.001f,
        )
    }

    @Test
    fun peakRefreshModeEscapes30Hz4kDockTrapInFitModes() {
        val m4k30 = mode(1, 3840, 2160, 30.0f)
        val m1440p60 = mode(2, 2560, 1440, 60.0f)
        val m1080p60 = mode(3, 1920, 1080, 60.0f)
        val m1080p120 = mode(4, 1920, 1080, 120.0f)
        val m720p60 = mode(5, 1280, 720, 60.0f)

        // Classic HDMI 1.4 dock: 4K@30Hz default + 1080p@60Hz available -> AUTO picks 60Hz mode.
        val autoMode = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m1080p60, m720p60),
            preset = DisplayClient.ExternalResolutionPreset.AUTO,
        )
        assertEquals(m1080p60.modeId, autoMode.modeId)

        // HDMI 1.4 dock under FIT_1440P with only 1080p@60Hz: still escapes 30Hz trap.
        val fit1440Fallback = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m1080p60, m720p60),
            preset = DisplayClient.ExternalResolutionPreset.FIT_1440P,
        )
        assertEquals(m1080p60.modeId, fit1440Fallback.modeId)

        // When 1080p@120Hz and 1440p@60Hz exist: FIT_1080P prefers peak 120Hz; FIT_1440P picks 1440p@60Hz.
        val fit1080Peak = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m1440p60, m1080p60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.FIT_1080P,
        )
        assertEquals(m1080p120.modeId, fit1080Peak.modeId)

        val fit1440Peak = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m1440p60, m1080p60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.FIT_1440P,
        )
        assertEquals(m1440p60.modeId, fit1440Peak.modeId)

        // NATIVE_1X / NATIVE_2X keep native 4K resolution and choose highest 4K refresh rate,
        // even when currentMode was previously lowered to 1080p@120Hz by a Fit preset.
        val m4k60 = mode(6, 3840, 2160, 60.0f)
        val nativeFrom4k30 = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m4k60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.NATIVE_2X,
        )
        assertEquals(m4k60.modeId, nativeFrom4k30.modeId)

        val native1xRecovery = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m1080p120,
            supportedModes = listOf(m4k30, m4k60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.NATIVE_1X,
        )
        assertEquals(m4k60.modeId, native1xRecovery.modeId)

        val native2xRecovery = ExternalDisplayPolicy.selectDisplayMode(
            currentMode = m1080p120,
            supportedModes = listOf(m4k30, m4k60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.NATIVE_2X,
        )
        assertEquals(m4k60.modeId, native2xRecovery.modeId)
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
        // Each of the 4 desktop signals triggers yield in AUTO mode.
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.AUTO,
                phoneSignals.copy(isDeskUiMode = true),
            ),
        )
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.AUTO,
                phoneSignals.copy(hasPcFeature = true),
            ),
        )
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.AUTO,
                phoneSignals.copy(activityDisplayId = 2),
            ),
        )
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.AUTO,
                phoneSignals.copy(isInMultiWindowMode = true),
            ),
        )
        // FORCE_PRESENTATION never yields even when all 4 signals are set.
        val allDesktop = ExternalDisplayPolicy.DesktopSignals(
            isDeskUiMode = true,
            hasPcFeature = true,
            activityDisplayId = 2,
            isInMultiWindowMode = true,
        )
        assertFalse(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.FORCE_PRESENTATION,
                allDesktop,
            ),
        )
        // NATIVE_DESKTOP always yields even on an ordinary phone.
        assertTrue(
            ExternalDisplayPolicy.shouldYieldToSystemDesktop(
                DisplayClient.ExternalDisplayMode.NATIVE_DESKTOP,
                phoneSignals,
            ),
        )
    }

    @Test
    fun sanitizesExternalPhysicalSizeWithinDpiAndDiagonalBounds() {
        // Standard 24-inch 1080p monitor (~92 DPI) passes through accurately.
        val (w24, h24) = ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(
            widthPx = 1920,
            heightPx = 1080,
            rawXdpi = 92f,
            rawYdpi = 92f,
            densityDpi = 160,
        )
        assertEquals(530, w24)
        assertEquals(298, h24)

        // Bogus 0 / NaN / 1600 DPI falls back to sane desktop dimensions (~23 in at 96 DPI).
        val (wBogus, hBogus) = ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(
            widthPx = 1920,
            heightPx = 1080,
            rawXdpi = 1600f,
            rawYdpi = Float.NaN,
            densityDpi = 420,
        )
        assertEquals(508, wBogus)
        assertEquals(286, hBogus)

        // Bogus DPI yielding sub-5-inch diagonal (e.g. 800x600 at 300 DPI = 3.3 in) is rejected.
        val (wTiny, hTiny) = ExternalDisplayPolicy.sanitizeExternalPhysicalSizeMm(
            widthPx = 800,
            heightPx = 600,
            rawXdpi = 300f,
            rawYdpi = 300f,
            densityDpi = 300,
        )
        val diagIn = kotlin.math.hypot(wTiny / 25.4, hTiny / 25.4)
        assertTrue("Expected diagonal in [5, 120] in, got $diagIn", diagIn in 5.0..120.0)
    }

    @Test
    fun sanitizesPhoneDpiWithinRangeAndAspectConsistency() {
        // Normal modern phone panel (440x442 DPI).
        val normal = ExternalDisplayPolicy.sanitizePhoneDpi(440f, 442f, densityDpi = 440)
        assertEquals(440f, normal.xdpi, 0.01f)
        assertEquals(442f, normal.ydpi, 0.01f)

        // Corrupted single axis (e.g. OEM reports 440 xdpi, 160 ydpi) snaps to consistent axis.
        val skewed = ExternalDisplayPolicy.sanitizePhoneDpi(440f, 160f, densityDpi = 440)
        assertEquals(440f, skewed.xdpi, 0.01f)
        assertEquals(440f, skewed.ydpi, 0.01f)

        // Out-of-range DPI (< 80 or > 800 or NaN) falls back to clamped densityDpi.
        val bad = ExternalDisplayPolicy.sanitizePhoneDpi(Float.NaN, 1200f, densityDpi = 420)
        assertEquals(420f, bad.xdpi, 0.01f)
        assertEquals(420f, bad.ydpi, 0.01f)

        // One valid axis + one invalid axis mirrors the valid axis.
        val oneBad = ExternalDisplayPolicy.sanitizePhoneDpi(0f, 395f, densityDpi = 400)
        assertEquals(395f, oneBad.xdpi, 0.01f)
        assertEquals(395f, oneBad.ydpi, 0.01f)

        // Physical mm math matches sanitized DPI across rotation.
        val (portW, portH) = ExternalDisplayPolicy.sanitizePhonePhysicalSizeMm(
            widthPx = 1080,
            heightPx = 2400,
            rawXdpi = 400f,
            rawYdpi = 400f,
            densityDpi = 400,
        )
        val (landW, landH) = ExternalDisplayPolicy.sanitizePhonePhysicalSizeMm(
            widthPx = 2400,
            heightPx = 1080,
            rawXdpi = 400f,
            rawYdpi = 400f,
            densityDpi = 400,
        )
        assertEquals(69, portW)
        assertEquals(152, portH)
        assertEquals(152, landW)
        assertEquals(69, landH)
    }

    @Test
    fun resolveExternalPlanCombinesModeSelectionKmsScaleAndPhysicalSize() {
        val m4k30 = mode(1, 3840, 2160, 30f)
        val m4k60 = mode(2, 3840, 2160, 60f)
        val m1080p120 = mode(3, 1920, 1080, 120f)

        // Pre-surface initial plan uses the preferred mode's dimensions and refresh rate.
        val initialPlan = ExternalDisplayPolicy.resolveExternalPlan(
            currentMode = m4k30,
            supportedModes = listOf(m4k30, m4k60),
            preset = DisplayClient.ExternalResolutionPreset.AUTO,
            rawXdpi = 163f,
            rawYdpi = 163f,
            densityDpi = 160,
        )
        assertEquals(m4k60.modeId, initialPlan.preferredModeId)
        assertEquals(3840, initialPlan.surfaceWidth)
        assertEquals(2160, initialPlan.surfaceHeight)
        assertEquals(1920, initialPlan.kmsWidth)
        assertEquals(1080, initialPlan.kmsHeight)
        assertEquals(60_000, initialPlan.refreshMhz)
        assertEquals(1.0f, initialPlan.scale, 0.001f)
        assertEquals(598, initialPlan.physWidthMm)
        assertEquals(337, initialPlan.physHeightMm)

        // Live-surface plan uses actual currentMode refresh rate even if preferredDisplayModeId
        // requested a higher-Hz mode that the OS/dock ignored.
        val liveIgnoredModePlan = ExternalDisplayPolicy.resolveExternalPlan(
            currentMode = m4k60,
            supportedModes = listOf(m4k60, m1080p120),
            preset = DisplayClient.ExternalResolutionPreset.FIT_1080P,
            rawXdpi = 163f,
            rawYdpi = 163f,
            densityDpi = 160,
            actualSurfaceWidth = 3840,
            actualSurfaceHeight = 2160,
        )
        assertEquals(m1080p120.modeId, liveIgnoredModePlan.preferredModeId)
        assertEquals(3840, liveIgnoredModePlan.surfaceWidth)
        assertEquals(2160, liveIgnoredModePlan.surfaceHeight)
        assertEquals(1920, liveIgnoredModePlan.kmsWidth)
        assertEquals(1080, liveIgnoredModePlan.kmsHeight)
        assertEquals(60_000, liveIgnoredModePlan.refreshMhz)
    }
}
