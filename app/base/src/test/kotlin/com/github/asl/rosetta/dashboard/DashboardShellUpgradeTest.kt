package com.github.asl.rosetta.dashboard

import android.os.Build
import androidx.core.graphics.Insets
import androidx.core.view.WindowInsetsCompat
import com.github.asl.rosetta.MainFragment
import com.github.asl.rosetta.dashboard.launch.DashboardSkeleton
import com.github.asl.rosetta.dashboard.launch.DashboardStatusCapsule
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import io.grpc.Status
import io.grpc.StatusException
import java.io.IOException
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class DashboardShellUpgradeTest {
    private class FakeWebUiControl : WebUiControl {
        override suspend fun ensureStarted(dockerSocketPath: String): Int = 18080

        override suspend fun mintLocalSession(): List<String> = emptyList()

        override suspend fun getEngineStatus(): String = "{}"
    }

    private fun fakeSession(port: Int = 41234): DashboardHost.Session = DashboardHost.Session(
        connection = DashboardHost.EngineConnection(
            supervisor = java.lang.reflect.Proxy.newProxyInstance(
                javaClass.classLoader,
                arrayOf(com.github.asl.process.Supervisor::class.java),
            ) { _, _, _ -> null } as com.github.asl.process.Supervisor,
            engine = java.lang.reflect.Proxy.newProxyInstance(
                javaClass.classLoader,
                arrayOf(com.github.asl.sys.engine.EngineControl::class.java),
            ) { _, _, _ -> "" } as com.github.asl.sys.engine.EngineControl,
            socketPath = "/tmp/docker.sock",
            supervisorLease = AutoCloseable {},
        ),
        webUi = FakeWebUiControl(),
        port = port,
        origin = "http://127.0.0.1:$port",
        cookies = listOf("rosetta_gate=abc"),
    )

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
    fun consumeImeInsetsStripsOnlyImeAndPreservesSystemBarsAndCutout() {
        val statusBars = Insets.of(0, 96, 0, 0)
        val navBars = Insets.of(0, 0, 0, 72)
        val cutout = Insets.of(0, 48, 0, 0)
        val ime = Insets.of(0, 0, 0, 840)

        val insetsByType = mutableMapOf(
            WindowInsetsCompat.Type.statusBars() to statusBars,
            WindowInsetsCompat.Type.navigationBars() to navBars,
            WindowInsetsCompat.Type.displayCutout() to cutout,
            WindowInsetsCompat.Type.ime() to ime,
        )
        val visibleByType = mutableMapOf(
            WindowInsetsCompat.Type.statusBars() to true,
            WindowInsetsCompat.Type.navigationBars() to true,
            WindowInsetsCompat.Type.displayCutout() to true,
            WindowInsetsCompat.Type.ime() to true,
        )

        MainFragment.consumeImeInsets(
            setInsets = { typeMask, value ->
                for (type in insetsByType.keys) {
                    if (typeMask and type != 0) insetsByType[type] = value
                }
            },
            setVisible = { typeMask, visible ->
                for (type in visibleByType.keys) {
                    if (typeMask and type != 0) visibleByType[type] = visible
                }
            },
        )

        assertEquals(Insets.NONE, insetsByType[WindowInsetsCompat.Type.ime()])
        assertEquals(false, visibleByType[WindowInsetsCompat.Type.ime()])
        assertEquals(statusBars, insetsByType[WindowInsetsCompat.Type.statusBars()])
        assertEquals(navBars, insetsByType[WindowInsetsCompat.Type.navigationBars()])
        assertEquals(cutout, insetsByType[WindowInsetsCompat.Type.displayCutout()])
        assertEquals(true, visibleByType[WindowInsetsCompat.Type.statusBars()])
        assertEquals(true, visibleByType[WindowInsetsCompat.Type.navigationBars()])
        assertEquals(true, visibleByType[WindowInsetsCompat.Type.displayCutout()])
    }

    @Test
    fun webContainerImePaddingHoldsDuringAnimationAndAppliesOnceOnEnd() {
        val applied = mutableListOf<Int>()
        val pendingFallback = mutableListOf<Runnable>()
        val controller = MainFragment.ImePaddingController(
            applyBottomPadding = applied::add,
            postApi30PrepareTimeout = pendingFallback::add,
            cancelApi30PrepareTimeout = pendingFallback::remove,
            sdkInt = Build.VERSION_CODES.UPSIDE_DOWN_CAKE,
        )

        // Open animation: hold padding at 0 across prepare/apply/start, apply 840 once on end.
        controller.onPrepare(WindowInsetsCompat.Type.ime())
        assertTrue(controller.isImeAnimating)
        controller.onApplyImeBottom(840)
        controller.onStart(WindowInsetsCompat.Type.ime(), durationMillis = 285L)
        assertEquals(emptyList<Int>(), applied)
        controller.onEnd(WindowInsetsCompat.Type.ime())
        assertFalse(controller.isImeAnimating)
        assertEquals(listOf(840), applied)

        // Non-IME system bar animation must never stall or alter IME padding.
        controller.onPrepare(WindowInsetsCompat.Type.systemBars())
        assertFalse(controller.isImeAnimating)
        controller.onStart(WindowInsetsCompat.Type.systemBars(), durationMillis = 200L)
        controller.onEnd(WindowInsetsCompat.Type.systemBars())
        assertEquals(listOf(840), applied)

        // Close animation: hold 840 steady across slide, clear to 0 once on end.
        controller.onPrepare(WindowInsetsCompat.Type.ime())
        controller.onApplyImeBottom(0)
        controller.onStart(WindowInsetsCompat.Type.ime(), durationMillis = 285L)
        assertEquals(listOf(840), applied)
        controller.onEnd(WindowInsetsCompat.Type.ime())
        assertEquals(listOf(840, 0), applied)

        // Non-animated dispatch (hardware keyboard / orientation change) applies immediately.
        controller.onApplyImeBottom(600)
        assertEquals(listOf(840, 0, 600), applied)

        // Showing native Display clears padding immediately and suppresses IME while covered.
        controller.setShowingDisplay(true)
        assertEquals(listOf(840, 0, 600, 0), applied)
        controller.onApplyImeBottom(720)
        assertEquals(listOf(840, 0, 600, 0), applied)
        controller.setShowingDisplay(false)
        assertEquals(listOf(840, 0, 600, 0, 720), applied)

        // API 30 orphaned onPrepare recovers cleanly on the posted fallback frame.
        val api30Applied = mutableListOf<Int>()
        val api30Callbacks = mutableListOf<Runnable>()
        val api30Controller = MainFragment.ImePaddingController(
            applyBottomPadding = api30Applied::add,
            postApi30PrepareTimeout = api30Callbacks::add,
            cancelApi30PrepareTimeout = api30Callbacks::remove,
            sdkInt = Build.VERSION_CODES.R,
        )
        api30Controller.onPrepare(WindowInsetsCompat.Type.ime())
        api30Controller.onApplyImeBottom(500)
        assertEquals(emptyList<Int>(), api30Applied)
        assertEquals(1, api30Callbacks.size)
        api30Callbacks.removeAt(0).run()
        assertFalse(api30Controller.isImeAnimating)
        assertEquals(listOf(500), api30Applied)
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

    @Test
    fun backendRecoveryGatesOnForegroundAndPreservesRelativePath(): Unit = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        try {
            val handedOver = true
            var uiStarted = false
            var sessionAlive = true
            val session = fakeSession()
            var prepareCount = 0
            var reloadCount = 0
            val reloadGate = CompletableDeferred<Unit>()

            val recovery = DashboardBackendRecovery(
                mainScope = scope,
                mainDispatcher = Dispatchers.Unconfined,
                isHandedOver = { handedOver },
                isUiStarted = { uiStarted },
                activeSession = { session },
                isSessionAlive = { sessionAlive },
                currentLastUrl = { "http://127.0.0.1:41234/settings/backups?page=2#s3" },
                onPrepareRecovery = { prepareCount++ },
                reloadDashboard = {
                    reloadCount++
                    reloadGate.await()
                },
                onRecoveryFailed = { fail("Unexpected recovery failure: $it") },
                syncCookies = { _, _ -> true },
            )

            // Death in background only marks pending; does not invoke restore or reload yet.
            sessionAlive = false
            recovery.onWebUiStateChanged(WebUiClient.State.Reconnecting)
            assertTrue(recovery.hasPendingOrActiveRecovery)
            assertEquals(0, prepareCount)
            assertEquals(0, reloadCount)

            // Returning to foreground starts recovery, keeps handedOver=true, preserves route.
            uiStarted = true
            assertTrue(recovery.maybeRecoverOnForeground())
            assertTrue(handedOver)
            assertTrue(recovery.hasPendingOrActiveRecovery)
            assertEquals(1, prepareCount)
            assertEquals(1, reloadCount)
            assertEquals("/settings/backups?page=2#s3", recovery.consumeRecoveryPath())
            assertNull(recovery.consumeRecoveryPath())

            // Re-scheduling while recovery is active reuses the in-flight job cleanly.
            recovery.scheduleRecovery()
            assertEquals(1, prepareCount)
            assertEquals(1, reloadCount)

            // Cancelling active recovery (e.g. cold re-bootstrap on Activity recreate) clears state.
            recovery.cancel()
            assertFalse(recovery.hasPendingOrActiveRecovery)
            assertNull(recovery.consumeRecoveryPath())

            reloadGate.complete(Unit)
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun refreshLocalSessionCoalescesConcurrentCallersAndRecoversWhenDead() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        try {
            val session = fakeSession()
            var sessionAlive = true
            val mintCalls = AtomicInteger(0)
            val syncCalls = AtomicInteger(0)
            val mintGate = CompletableDeferred<Unit>()
            var prepareCount = 0
            var reloadCount = 0

            val recovery = DashboardBackendRecovery(
                mainScope = scope,
                mainDispatcher = Dispatchers.Unconfined,
                isHandedOver = { true },
                isUiStarted = { true },
                activeSession = { session },
                isSessionAlive = { sessionAlive },
                currentLastUrl = { "http://127.0.0.1:41234/images" },
                onPrepareRecovery = { prepareCount++ },
                reloadDashboard = { reloadCount++ },
                onRecoveryFailed = { fail("Unexpected failure: $it") },
                mintCookies = {
                    mintCalls.incrementAndGet()
                    mintGate.await()
                    listOf("rosetta_session=fresh")
                },
                syncCookies = { _, cookies ->
                    assertEquals(listOf("rosetta_session=fresh"), cookies)
                    syncCalls.incrementAndGet()
                    true
                },
            )

            // 8 concurrent callers coalesce into a single mintLocalSession + cookie sync.
            // Run on runBlocking's single-threaded event loop so all 8 enter runSingleFlight
            // before mintGate is released (deterministic, zero thread-scheduling flakiness).
            val jobs = List(8) {
                async { recovery.refreshLocalSession() }
            }
            repeat(10) { kotlinx.coroutines.yield() }
            assertEquals(1, mintCalls.get())
            mintGate.complete(Unit)
            jobs.awaitAll()
            assertEquals(1, mintCalls.get())
            assertEquals(1, syncCalls.get())
            assertEquals(0, prepareCount)

            // When session dies, refreshLocalSession triggers backend recovery and signals UNAVAILABLE.
            sessionAlive = false
            try {
                recovery.refreshLocalSession()
                fail("Expected UNAVAILABLE when session is dead")
            } catch (error: StatusException) {
                assertEquals(Status.Code.UNAVAILABLE, error.status.code)
            }
            assertEquals(1, prepareCount)
            assertEquals(1, reloadCount)
            assertEquals("/images", recovery.consumeRecoveryPath())

            // Recovery failure propagates to onRecoveryFailed callback.
            var capturedError: Exception? = null
            val failingRecovery = DashboardBackendRecovery(
                mainScope = scope,
                mainDispatcher = Dispatchers.Unconfined,
                isHandedOver = { true },
                isUiStarted = { true },
                activeSession = { session },
                isSessionAlive = { false },
                currentLastUrl = { "http://127.0.0.1:41234/containers" },
                onPrepareRecovery = {},
                reloadDashboard = { throw IOException("bind failed") },
                onRecoveryFailed = { capturedError = it },
                syncCookies = { _, _ -> true },
            )
            failingRecovery.scheduleRecovery()?.join()
            assertEquals("bind failed", capturedError?.message)
        } finally {
            scope.cancel()
        }
    }
}
