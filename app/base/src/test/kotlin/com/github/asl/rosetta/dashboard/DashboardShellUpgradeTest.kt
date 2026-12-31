package com.github.asl.rosetta.dashboard

import androidx.core.graphics.Insets
import com.github.asl.rosetta.ImePaddingState
import com.github.asl.rosetta.dashboard.launch.DashboardSkeleton
import com.github.asl.rosetta.dashboard.launch.DashboardStatusCapsule
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DashboardShellUpgradeTest {
    @Test
    fun viewportImeZeroesBottomInsetWithoutPerFrameChurn() {
        val bars = Insets.of(12, 96, 18, 72)

        // Endpoints determine steady imeOpen across cold start, open, height change, and close.
        assertFalse(DashboardViewport.resolveImeOpen(sourceBottomPx = 0, targetBottomPx = 0))
        assertTrue(DashboardViewport.resolveImeOpen(sourceBottomPx = 0, targetBottomPx = 840))
        assertTrue(DashboardViewport.resolveImeOpen(sourceBottomPx = 840, targetBottomPx = 840))
        assertTrue(DashboardViewport.resolveImeOpen(sourceBottomPx = 840, targetBottomPx = 960))
        assertTrue(DashboardViewport.resolveImeOpen(sourceBottomPx = 840, targetBottomPx = 0))

        val closedCss = DashboardViewport.buildInsetCss(bars, imeOpen = false, density = 3f)
        assertEquals("32.0px", closedCss["--rosetta-inset-top"])
        assertEquals("24.0px", closedCss["--rosetta-inset-bottom"])
        assertEquals("4.0px", closedCss["--rosetta-inset-left"])
        assertEquals("6.0px", closedCss["--rosetta-inset-right"])
        assertFalse(closedCss.containsKey("--rosetta-ime-height"))

        val openCss = DashboardViewport.buildInsetCss(bars, imeOpen = true, density = 3f)
        assertEquals("32.0px", openCss["--rosetta-inset-top"])
        assertEquals("0px", openCss["--rosetta-inset-bottom"])
        assertEquals("4.0px", openCss["--rosetta-inset-left"])
        assertEquals("6.0px", openCss["--rosetta-inset-right"])
        assertFalse(openCss.containsKey("--rosetta-ime-height"))

        // Steady open CSS stays structurally equal across animated/resized keyboard heights so
        // MutableStateFlow<ViewportState> emits at most once on open and once on close.
        val openStateA = DashboardHost.ViewportState(insets = openCss, imeOpen = true)
        val openStateB = DashboardHost.ViewportState(
            insets = DashboardViewport.buildInsetCss(bars, imeOpen = true, density = 3f),
            imeOpen = true,
        )
        assertEquals(openStateA, openStateB)

        val protoOpen = openStateA.toProto()
        assertTrue(protoOpen.imeOpen)
        assertEquals("0px", protoOpen.cssPropertiesMap["--rosetta-inset-bottom"])
        assertFalse(protoOpen.cssPropertiesMap.containsKey("--rosetta-ime-height"))

        val protoClosed = DashboardHost.ViewportState(insets = closedCss, imeOpen = false).toProto()
        assertFalse(protoClosed.imeOpen)
        assertEquals("24.0px", protoClosed.cssPropertiesMap["--rosetta-inset-bottom"])
    }

    @Test
    fun webContainerImePaddingHoldsDuringAnimationAndAppliesOnceOnEnd() {
        val state = ImePaddingState()

        // Open animation: hold padding steady across prepare/apply/start, emit 840 once on end.
        state.onImePrepare()
        assertTrue(state.isImePrepared)
        assertNull(state.onApplyImeBottom(840))
        state.onImeStart(durationMillis = 285L)
        assertFalse(state.isImePrepared)
        assertEquals(840, state.onImeEnd())
        assertNull(state.onImeEnd())

        // Close animation: hold 840 steady across slide, clear to 0 once on end.
        state.onImePrepare()
        assertNull(state.onApplyImeBottom(0))
        state.onImeStart(durationMillis = 285L)
        assertEquals(0, state.onImeEnd())

        // Non-animated dispatch (hardware keyboard / orientation change) applies immediately.
        assertEquals(600, state.onApplyImeBottom(600))
        assertNull(state.onApplyImeBottom(600))

        // Showing native Display clears padding immediately and suppresses IME while covered.
        assertEquals(0, state.setShowingDisplay(true))
        assertNull(state.onApplyImeBottom(720))
        assertEquals(720, state.setShowingDisplay(false))

        // API 30 orphaned onPrepare recovers cleanly on fallback timeout.
        val api30 = ImePaddingState()
        api30.onImePrepare()
        assertNull(api30.onApplyImeBottom(500))
        assertTrue(api30.isImePrepared)
        assertEquals(500, api30.onPrepareFallbackTimeout())
        assertFalse(api30.isImePrepared)
        assertNull(api30.onPrepareFallbackTimeout())
    }

    @Test
    fun extractRecoveryPathPreservesLoopbackPathQueryAndFragment() {
        assertEquals(
            "/containers/abc?tab=logs&tail=50#bottom",
            DashboardShellActions.extractRecoveryPath(
                "http://127.0.0.1:41234/containers/abc?tab=logs&tail=50#bottom",
            ),
        )
        assertEquals(
            "/settings/docker",
            DashboardShellActions.extractRecoveryPath("http://127.0.0.1:50001/settings/docker"),
        )
        assertEquals(
            "/",
            DashboardShellActions.extractRecoveryPath("http://127.0.0.1:50001/"),
        )
        assertNull(DashboardShellActions.extractRecoveryPath("http://127.0.0.1:50001"))
        assertNull(DashboardShellActions.extractRecoveryPath("https://example.com/containers"))
        assertNull(DashboardShellActions.extractRecoveryPath("about:blank"))
        assertNull(DashboardShellActions.extractRecoveryPath(null))
    }

    @Test
    fun parseAllowedExternalUrlPermitsOnlyHttpAndHttpsWithHost() {
        assertEquals(
            "https://docs.docker.com/engine/",
            DashboardShellActions.parseAllowedExternalUrl("  https://docs.docker.com/engine/  "),
        )
        assertEquals(
            "HTTP://example.com:8080/path?q=1#top",
            DashboardShellActions.parseAllowedExternalUrl("HTTP://example.com:8080/path?q=1#top"),
        )
        assertNull(DashboardShellActions.parseAllowedExternalUrl("javascript:alert(1)"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl("file:///etc/passwd"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl("intent://scan/#Intent;end"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl("http://"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl("http://:8080/foo"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl("https://bad host/foo"))
        assertNull(DashboardShellActions.parseAllowedExternalUrl(""))
    }

    @Test
    fun devicePixelRatioProbeMatchesWithinToleranceAndRejectsStaleDipScale() {
        assertTrue(DashboardWebViewConfigurator.isDevicePixelRatioMatching("2.75", 440))
        assertTrue(DashboardWebViewConfigurator.isDevicePixelRatioMatching("2.79", 440))
        assertTrue(DashboardWebViewConfigurator.isDevicePixelRatioMatching("2.71", 440))
        assertTrue(DashboardWebViewConfigurator.isDevicePixelRatioMatching("\"3\"", 480))
        assertTrue(DashboardWebViewConfigurator.isDevicePixelRatioMatching("null", 0))

        assertFalse(DashboardWebViewConfigurator.isDevicePixelRatioMatching("3.0", 440))
        assertFalse(DashboardWebViewConfigurator.isDevicePixelRatioMatching("2.69", 440))
        assertFalse(DashboardWebViewConfigurator.isDevicePixelRatioMatching("null", 440))
        assertFalse(DashboardWebViewConfigurator.isDevicePixelRatioMatching(null, 440))
        assertFalse(DashboardWebViewConfigurator.isDevicePixelRatioMatching("NaN", 440))
    }

    @Test
    fun downloadMimeInferenceCoversStructuredFormatsAndFallback() {
        assertEquals("application/json", DashboardPrompts.inferDownloadMimeType("inspect.json"))
        assertEquals("application/json", DashboardPrompts.inferDownloadMimeType("REPORT.JSON"))
        assertEquals("application/gzip", DashboardPrompts.inferDownloadMimeType("backup.tar.gz"))
        assertEquals("application/gzip", DashboardPrompts.inferDownloadMimeType("vol.tgz"))
        assertEquals("text/csv", DashboardPrompts.inferDownloadMimeType("metrics.csv"))
        assertEquals(
            "application/octet-stream",
            DashboardPrompts.inferDownloadMimeType("cpu.pprof"),
        )
        assertEquals(
            "application/octet-stream",
            DashboardPrompts.inferDownloadMimeType("archive.bin"),
        )
        assertEquals(
            "application/octet-stream",
            DashboardPrompts.inferDownloadMimeType("download"),
        )
    }

    @Test
    fun skeletonAndCapsuleAlignOnHeightBreakpointAndSideInsets() {
        assertFalse(DashboardSkeleton.isExpandedLayout(widthDp = 872f, heightDp = 392f))
        assertFalse(DashboardSkeleton.isExpandedLayout(widthDp = 599f, heightDp = 800f))
        assertTrue(DashboardSkeleton.isExpandedLayout(widthDp = 600f, heightDp = 500f))

        // Landscape phone (872x392dp @ 3x) with left cutout (120px) and right 3-button nav (144px).
        val landscapeInsets = Insets.of(120, 0, 144, 0)
        val landscape = DashboardStatusCapsule.computePlacement(
            windowWidthPx = 2616,
            windowHeightPx = 1176,
            density = 3f,
            insets = landscapeInsets,
        )
        assertTrue(landscape.leftPx >= landscapeInsets.left)
        assertTrue(landscape.leftPx + landscape.widthPx <= 2616 - landscapeInsets.right)
        assertEquals(72, landscape.bottomMarginPx)

        // Compact portrait phone (360x780dp @ 3x) with asymmetric left inset.
        val compactInsets = Insets.of(60, 96, 0, 48)
        val compact = DashboardStatusCapsule.computePlacement(
            windowWidthPx = 1080,
            windowHeightPx = 2340,
            density = 3f,
            insets = compactInsets,
        )
        assertTrue(compact.leftPx >= compactInsets.left)
        assertTrue(compact.leftPx + compact.widthPx <= 1080)

        // Expanded tablet (900x700dp @ 2x) includes desktop status bar height in bottom margin.
        val tablet = DashboardStatusCapsule.computePlacement(
            windowWidthPx = 1800,
            windowHeightPx = 1400,
            density = 2f,
            insets = Insets.of(0, 48, 0, 32),
        )
        assertEquals(32 + 64 + 16 + 48, tablet.bottomMarginPx)
    }
}
