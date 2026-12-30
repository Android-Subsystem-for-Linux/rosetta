package com.github.asl.rosetta.dashboard

import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.Lifecycle
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class DashboardHostTest {
    @After
    fun tearDown() {
        Dispatchers.resetMain()
    }

    @Test
    fun resetBackendInvalidatesStaleDeadOrSupersededBinderWithoutReconnectingHealthyClient() =
        runTest {
            val dispatcher = StandardTestDispatcher(testScheduler)
            Dispatchers.setMain(dispatcher)
            val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=token-1"))
            val harness = DashboardHostTestHarness(dispatcher, b1, autoCompleteFirstFrame = true)
            val owner = TestLifecycleOwner().apply {
                registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
                registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
            }
            try {
                val frame = harness.host.awaitFirstFrame(owner.lifecycle)
                harness.host.markHandedOver(frame)
                assertEquals(1, b1.ensureStartedCalls)
                assertEquals("http://127.0.0.1:41001", harness.loads.single().origin)

                // Simulate :webui killed and auto-reconnected by BIND_AUTO_CREATE with live B2.
                val b2 = FakeWebUiControl(port = 42002, cookies = listOf("rosetta_gate=token-2"))
                b1.binder.alive = false
                harness.gateway.emit(WebUiClient.State.Connected(b2))

                // resetBackend must invalidate TASK_WEBUI_CONNECT (cached B1 != current B2)
                // without tearing down healthy B2 via WebUiClient.reconnect().
                harness.host.resetBackend()
                assertEquals(0, harness.gateway.reconnectCalls)
                assertNull(
                    harness.startupEngine.getCompletedOrNull<WebUiControl>(
                        DashboardStartupTasks.TASK_WEBUI_CONNECT,
                    ),
                )
                assertNotNull(
                    harness.startupEngine.getCompletedOrNull<DashboardHost.EngineConnection>(
                        DashboardStartupTasks.TASK_SUPERVISOR_ENGINE,
                    ),
                )

                // Next bootstrap recovers on B2 without touching dead B1 (no DeadObjectException).
                harness.host.awaitFirstFrame(owner.lifecycle)
                assertEquals(1, b1.ensureStartedCalls)
                assertEquals(1, b2.ensureStartedCalls)
                assertEquals(1, b2.mintSessionCalls)
                assertEquals("http://127.0.0.1:42002", harness.loads.last().origin)
                assertTrue(harness.events.contains("setCookie:rosetta_gate=token-2"))

                // Even if cached B2 still reports alive, replacing WebUiClient with B3 invalidates
                // TASK_WEBUI_CONNECT because cached B2 !== currentOrNull() (B3).
                val b3 = FakeWebUiControl(port = 43003, cookies = listOf("rosetta_gate=token-3"))
                harness.gateway.emit(WebUiClient.State.Connected(b3))
                harness.host.resetBackend()
                assertEquals(0, harness.gateway.reconnectCalls)
                assertNull(
                    harness.startupEngine.getCompletedOrNull<WebUiControl>(
                        DashboardStartupTasks.TASK_WEBUI_CONNECT,
                    ),
                )
            } finally {
                harness.close()
            }
        }

    @Test
    fun resetBackendReconnectsDeadClientAndPreservesInProgressBindUnlessForced() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=token-1"))
        val harness = DashboardHostTestHarness(dispatcher, b1, autoCompleteFirstFrame = true)
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            harness.host.awaitFirstFrame(owner.lifecycle)
            assertEquals(1, harness.webUiConnectCount)

            // Healthy engine + matching live B1: only TASK_WEBUI_READY is invalidated.
            harness.host.resetBackend()
            assertEquals(0, harness.gateway.reconnectCalls)
            assertSame(
                b1,
                harness.startupEngine.getCompletedOrNull<WebUiControl>(
                    DashboardStartupTasks.TASK_WEBUI_CONNECT,
                ),
            )
            assertNull(
                harness.startupEngine.getCompletedOrNull<DashboardHost.Session>(
                    DashboardStartupTasks.TASK_WEBUI_READY,
                ),
            )

            // Automatic recovery (forceReconnect = false) does not tear down State.Reconnecting.
            harness.host.awaitFirstFrame(owner.lifecycle)
            b1.binder.alive = false
            harness.gateway.emit(WebUiClient.State.Reconnecting)
            harness.host.resetBackend(forceReconnect = false)
            assertEquals(0, harness.gateway.reconnectCalls)
            assertNull(
                harness.startupEngine.getCompletedOrNull<WebUiControl>(
                    DashboardStartupTasks.TASK_WEBUI_CONNECT,
                ),
            )

            // Manual retry (forceReconnect = true) forces reconnect even from Reconnecting.
            harness.host.resetBackend(forceReconnect = true)
            assertEquals(1, harness.gateway.reconnectCalls)

            // Terminal Failed(BINDING_DIED) triggers reconnect even when forceReconnect = false.
            harness.gateway.emit(WebUiClient.State.Failed(WebUiClient.Failure.BINDING_DIED))
            harness.host.resetBackend(forceReconnect = false)
            assertEquals(2, harness.gateway.reconnectCalls)
        } finally {
            harness.close()
        }
    }

    @Test
    fun runtimeWebUiRestartInForegroundReloadsOncePreservingPathAndNewCookie() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=token-1"))
        val harness = DashboardHostTestHarness(dispatcher, b1, autoCompleteFirstFrame = false)
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            harness.host.bindUiForTest(owner.lifecycle) { harness.restoringCount++ }
            val bootstrap = launch {
                val frame = harness.host.awaitFirstFrame(owner.lifecycle)
                harness.host.markHandedOver(frame)
            }
            runCurrent()
            assertEquals(1, harness.loads.size)
            harness.loads[0].bridge.completeFirstFrame(sampleDashboardFrame())
            runCurrent()
            assertTrue(bootstrap.isCompleted)

            // User navigated to a sub-route before :webui restarted.
            harness.lastUrl = "http://127.0.0.1:41001/settings/docker?tab=1#registry"

            // Cascading Reconnecting + DeathRecipient + Connected(B2) deduplicates cleanly without
            // interrupting BIND_AUTO_CREATE via reconnect().
            val b2 = FakeWebUiControl(port = 42002, cookies = listOf("rosetta_gate=token-2"))
            harness.gateway.emit(WebUiClient.State.Reconnecting)
            b1.binder.die()
            runCurrent()
            assertEquals(0, harness.gateway.reconnectCalls)
            assertEquals(1, harness.restoringCount)

            harness.gateway.emit(WebUiClient.State.Connected(b2))
            runCurrent()

            assertEquals(1, harness.restoringCount)
            assertEquals(0, harness.gateway.reconnectCalls)
            assertEquals(1, b2.ensureStartedCalls)
            assertEquals(1, b2.mintSessionCalls)
            assertEquals(2, harness.loads.size)
            val reload = harness.loads[1]
            assertEquals("http://127.0.0.1:42002", reload.origin)
            assertEquals(
                "http://127.0.0.1:42002/settings/docker?tab=1#registry",
                reload.url,
            )
            assertTrue(reload.freshSession)
            assertNull(harness.host.pageFailure.value)
        } finally {
            harness.close()
        }
    }

    @Test
    fun runtimeWebUiRestartDefersWhileStoppedOrPausedAndRecoversOnForegroundResume() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=token-1"))
        val harness = DashboardHostTestHarness(dispatcher, b1, autoCompleteFirstFrame = true)
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            harness.host.bindUiForTest(owner.lifecycle) { harness.restoringCount++ }
            val frame1 = harness.host.awaitFirstFrame(owner.lifecycle)
            harness.host.markHandedOver(frame1)
            runCurrent()

            // Backgrounded (ON_STOP): :webui restart must defer until ON_START.
            owner.registry.handleLifecycleEvent(Lifecycle.Event.ON_STOP)
            val b2 = FakeWebUiControl(port = 42002, cookies = listOf("rosetta_gate=token-2"))
            b1.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b2))
            runCurrent()
            assertEquals(0, b2.ensureStartedCalls)
            assertEquals(1, harness.loads.size)

            owner.registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
            runCurrent()
            assertEquals(1, b2.ensureStartedCalls)
            assertEquals(2, harness.loads.size)
            assertEquals("http://127.0.0.1:42002", harness.loads.last().origin)

            // Paused behind native Display: restart must defer until setPaused(false).
            harness.host.setPaused(true)
            val b3 = FakeWebUiControl(port = 43003, cookies = listOf("rosetta_gate=token-3"))
            b2.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b3))
            runCurrent()
            assertEquals(0, b3.ensureStartedCalls)
            assertEquals(2, harness.loads.size)

            harness.host.setPaused(false)
            runCurrent()
            assertEquals(1, b3.ensureStartedCalls)
            assertEquals(3, harness.loads.size)
            assertEquals("http://127.0.0.1:43003", harness.loads.last().origin)
        } finally {
            harness.close()
        }
    }

    @Test
    fun runtimeWebUiRecoveryCapsCrashLoopAndResetsAfterManualRetryOrStableWindow() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=t1"))
        val harness = DashboardHostTestHarness(
            dispatcher = dispatcher,
            initialWebUi = b1,
            autoCompleteFirstFrame = true,
            nowMs = 1_000L,
        )
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            harness.host.bindUiForTest(owner.lifecycle)
            val frame1 = harness.host.awaitFirstFrame(owner.lifecycle)
            harness.host.markHandedOver(frame1)
            runCurrent()

            // Auto-recovery #1 within stability window.
            harness.nowMs = 2_000L
            val b2 = FakeWebUiControl(port = 42002, cookies = listOf("rosetta_gate=t2"))
            b1.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b2))
            runCurrent()
            assertEquals(1, b2.ensureStartedCalls)

            // Auto-recovery #2 within stability window.
            harness.nowMs = 3_000L
            val b3 = FakeWebUiControl(port = 43003, cookies = listOf("rosetta_gate=t3"))
            b2.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b3))
            runCurrent()
            assertEquals(1, b3.ensureStartedCalls)

            // 3rd rapid crash within 30s stops auto-retrying and surfaces pageFailure.
            harness.nowMs = 4_000L
            val b4 = FakeWebUiControl(port = 44004, cookies = listOf("rosetta_gate=t4"))
            b3.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b4))
            runCurrent()
            assertEquals(0, b4.ensureStartedCalls)
            assertNotNull(harness.host.pageFailure.value)

            // Manual retry clears failure and resets recovery budget.
            harness.host.retry()
            val frame4 = harness.host.awaitFirstFrame(owner.lifecycle)
            harness.host.markHandedOver(frame4)
            runCurrent()
            assertEquals(1, b4.ensureStartedCalls)
            assertNull(harness.host.pageFailure.value)

            // Crash after 30s stable window auto-recovers again.
            harness.nowMs = 40_000L
            val b5 = FakeWebUiControl(port = 45005, cookies = listOf("rosetta_gate=t5"))
            b4.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b5))
            runCurrent()
            assertEquals(1, b5.ensureStartedCalls)
        } finally {
            harness.close()
        }
    }

    @Test
    fun webUiDeathDuringBootstrapFailsFastAndDuringHandOffTriggersRecovery() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=t1"))
        val harness = DashboardHostTestHarness(dispatcher, b1, autoCompleteFirstFrame = false)
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            harness.host.bindUiForTest(owner.lifecycle) { harness.restoringCount++ }

            // Subcase A: :webui dies while awaiting firstFrame -> fails immediately (no 45s hang).
            var bootstrapError: Throwable? = null
            val firstAttempt = launch {
                try {
                    harness.host.awaitFirstFrame(owner.lifecycle)
                } catch (error: IOException) {
                    bootstrapError = error
                }
            }
            runCurrent()
            assertEquals(1, harness.loads.size)
            val b2 = FakeWebUiControl(port = 42002, cookies = listOf("rosetta_gate=t2"))
            b1.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b2))
            runCurrent()
            assertTrue(firstAttempt.isCompleted)
            assertNotNull(bootstrapError)

            // Subcase B: :webui dies during handOff animation (after firstFrame, pre handover)
            // -> markHandedOver immediately schedules recovery onto B3 instead of stranding on P2.
            harness.host.retry()
            var secondFrame: DashboardBridge.Frame? = null
            val secondAttempt = launch {
                secondFrame = harness.host.awaitFirstFrame(owner.lifecycle)
            }
            runCurrent()
            assertEquals(2, harness.loads.size)
            harness.loads[1].bridge.completeFirstFrame(sampleDashboardFrame())
            runCurrent()
            assertTrue(secondAttempt.isCompleted)

            val b3 = FakeWebUiControl(port = 43003, cookies = listOf("rosetta_gate=t3"))
            b2.binder.die()
            harness.gateway.emit(WebUiClient.State.Connected(b3))
            runCurrent()
            assertEquals(0, b3.ensureStartedCalls)

            harness.host.markHandedOver(checkNotNull(secondFrame))
            runCurrent()
            assertEquals(1, b3.ensureStartedCalls)
            assertEquals(3, harness.loads.size)
            assertEquals("http://127.0.0.1:43003", harness.loads.last().origin)
            assertTrue(harness.loads.last().freshSession)
        } finally {
            harness.close()
        }
    }

    @Test
    fun loadDashboardAwaitsSetCookieCallbacksAndFlushBeforeLoadingPage() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(
            port = 41001,
            cookies = listOf(
                "rosetta_gate=gate-1; Path=/; HttpOnly; SameSite=Strict",
                "access_token=jwt-1; Path=/; HttpOnly",
            ),
        )
        val cookies = RecordingCookieManager(autoComplete = false)
        val harness = DashboardHostTestHarness(dispatcher, b1, cookieManager = cookies)
        val conn = DashboardHost.EngineConnection(
            supervisor = harness.supervisor,
            engine = harness.engine,
            socketPath = "/tmp/docker.sock",
            supervisorLease = AutoCloseable {},
        )
        val session = DashboardHost.Session(
            connection = conn,
            webUi = b1,
            port = 41001,
            origin = "http://127.0.0.1:41001",
            cookies = b1.cookies,
        )
        try {
            val loadJob = launch {
                harness.host.loadDashboard(
                    session = session,
                    cookieManager = cookies,
                    viewportSize = { IntSize(1080, 2400) },
                    postVisualState = { it() },
                    loadPage = { origin, url, bridge, fresh ->
                        cookies.events += "load:$url"
                        harness.loads += RecordedLoadCall(origin, url, bridge, fresh)
                    },
                )
            }
            advanceUntilIdle()

            // First cookie issued; second cookie, flush, and page load must all wait.
            assertEquals(1, cookies.pending.size)
            assertEquals(
                listOf("setCookie:rosetta_gate=gate-1; Path=/; HttpOnly; SameSite=Strict"),
                cookies.events,
            )
            assertTrue(harness.loads.isEmpty())

            // Duplicate callback delivery must be ignored (resumes at most once).
            val first = cookies.pending.removeFirst()
            first.callback?.onReceiveValue(true)
            first.callback?.onReceiveValue(true)
            advanceUntilIdle()

            // Second cookie issued; flush and page load still wait for its callback.
            assertEquals(1, cookies.pending.size)
            assertTrue(harness.loads.isEmpty())
            assertFalse(cookies.events.contains("flush"))

            cookies.pending.removeFirst().callback?.onReceiveValue(true)
            advanceUntilIdle()

            assertTrue(loadJob.isCompleted)
            assertEquals(
                listOf(
                    "setCookie:rosetta_gate=gate-1; Path=/; HttpOnly; SameSite=Strict",
                    "setCookie:access_token=jwt-1; Path=/; HttpOnly",
                    "flush",
                    "load:http://127.0.0.1:41001/containers",
                ),
                cookies.events,
            )
        } finally {
            harness.close()
        }
    }

    @Test
    fun loadDashboardCancellationDuringCookieSyncSkipsFlushAndLoad() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=gate-1"))
        val cookies = RecordingCookieManager(autoComplete = false)
        val harness = DashboardHostTestHarness(dispatcher, b1, cookieManager = cookies)
        val conn = DashboardHost.EngineConnection(
            supervisor = harness.supervisor,
            engine = harness.engine,
            socketPath = "/tmp/docker.sock",
            supervisorLease = AutoCloseable {},
        )
        val session = DashboardHost.Session(
            connection = conn,
            webUi = b1,
            port = 41001,
            origin = "http://127.0.0.1:41001",
            cookies = b1.cookies,
        )
        try {
            val loadJob = launch {
                harness.host.loadDashboard(
                    session = session,
                    cookieManager = cookies,
                    viewportSize = { IntSize(1080, 2400) },
                    postVisualState = { it() },
                    loadPage = { origin, url, bridge, fresh ->
                        cookies.events += "load:$url"
                        harness.loads += RecordedLoadCall(origin, url, bridge, fresh)
                    },
                )
            }
            advanceUntilIdle()
            assertEquals(1, cookies.pending.size)

            loadJob.cancel()
            advanceUntilIdle()

            // Late callback arriving after cancellation must not throw, flush, or load.
            cookies.pending.removeFirst().callback?.onReceiveValue(true)
            advanceUntilIdle()

            assertEquals(listOf("setCookie:rosetta_gate=gate-1"), cookies.events)
            assertTrue(harness.loads.isEmpty())
        } finally {
            harness.close()
        }
    }

    @Test
    fun refreshLocalSessionAwaitsAsyncSetCookieAndFlushBeforeReturning() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(dispatcher)
        val b1 = FakeWebUiControl(port = 41001, cookies = listOf("rosetta_gate=gate-1"))
        val cookies = RecordingCookieManager(autoComplete = false)
        val harness = DashboardHostTestHarness(dispatcher, b1, cookieManager = cookies)
        val owner = TestLifecycleOwner().apply {
            registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
            registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        }
        try {
            val bootstrap = launch {
                val frame = harness.host.awaitFirstFrame(owner.lifecycle)
                harness.host.markHandedOver(frame)
            }
            runCurrent()
            cookies.pending.removeFirst().callback?.onReceiveValue(true)
            runCurrent()
            harness.loads[0].bridge.completeFirstFrame(sampleDashboardFrame())
            runCurrent()
            assertTrue(bootstrap.isCompleted)

            // Trigger 401 refreshLocalSession with a fresh token; must suspend until setCookie +
            // flush complete before returning to JS to retry.
            cookies.events.clear()
            b1.cookies = listOf("rosetta_session=fresh-2")
            var refreshReturned = false
            val refreshJob = launch {
                harness.host.backendRecovery.refreshLocalSession()
                cookies.events += "refreshReturned"
                refreshReturned = true
            }
            runCurrent()
            assertFalse(refreshReturned)
            assertEquals(1, cookies.pending.size)
            assertEquals(listOf("setCookie:rosetta_session=fresh-2"), cookies.events)

            cookies.pending.removeFirst().callback?.onReceiveValue(true)
            runCurrent()

            assertTrue(refreshJob.isCompleted)
            assertTrue(refreshReturned)
            assertEquals(
                listOf("setCookie:rosetta_session=fresh-2", "flush", "refreshReturned"),
                cookies.events,
            )
        } finally {
            harness.close()
        }
    }
}
