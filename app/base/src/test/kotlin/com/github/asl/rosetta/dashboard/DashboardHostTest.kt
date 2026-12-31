package com.github.asl.rosetta.dashboard

import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DashboardHostTest {
    @Test
    fun resetPlanInvalidatesOnlyAffectedTasksAndRespectsInProgressBind() {
        // Healthy engine + valid current WebUI: only invalidate webui_ready, never reconnect.
        assertEquals(
            BackendResetPlan(
                releaseEngine = false,
                reconnectWebUi = false,
                invalidateEngine = false,
                invalidateWebUiConnect = false,
                invalidateWebUiReady = true,
            ),
            BackendResetPlan.compute(
                engineAlive = true,
                webUiClientAlive = true,
                cachedWebUiValid = true,
                bindInProgress = false,
                forceReconnect = false,
            ),
        )

        // Superseded/stale cached WebUI while new client is live: invalidate connect only.
        assertEquals(
            BackendResetPlan(
                releaseEngine = false,
                reconnectWebUi = false,
                invalidateEngine = false,
                invalidateWebUiConnect = true,
                invalidateWebUiReady = false,
            ),
            BackendResetPlan.compute(
                engineAlive = true,
                webUiClientAlive = true,
                cachedWebUiValid = false,
                bindInProgress = false,
                forceReconnect = false,
            ),
        )

        // Auto-recovery during Reconnecting preserves in-progress bind; manual retry forces it.
        val autoReconnecting = BackendResetPlan.compute(
            engineAlive = true,
            webUiClientAlive = false,
            cachedWebUiValid = false,
            bindInProgress = true,
            forceReconnect = false,
        )
        assertFalse(autoReconnecting.reconnectWebUi)
        assertTrue(autoReconnecting.invalidateWebUiConnect)

        val manualReconnecting = BackendResetPlan.compute(
            engineAlive = false,
            webUiClientAlive = false,
            cachedWebUiValid = false,
            bindInProgress = true,
            forceReconnect = true,
        )
        assertTrue(manualReconnecting.releaseEngine)
        assertTrue(manualReconnecting.invalidateEngine)
        assertTrue(manualReconnecting.reconnectWebUi)
        assertTrue(manualReconnecting.invalidateWebUiConnect)
        assertFalse(manualReconnecting.invalidateWebUiReady)

        // Terminal failure (not in-progress) reconnects even when forceReconnect = false.
        val terminalFailure = BackendResetPlan.compute(
            engineAlive = true,
            webUiClientAlive = false,
            cachedWebUiValid = false,
            bindInProgress = false,
            forceReconnect = false,
        )
        assertTrue(terminalFailure.reconnectWebUi)
    }

    @Test
    fun recoveryStateGatesOnForegroundPreservesPathAndDeduplicatesActiveReload() {
        val state = BackendRecoveryState()

        // Disconnect before handover fails bootstrap immediately without scheduling reload.
        assertEquals(
            BackendRecoveryState.Action.FAIL_BOOTSTRAP,
            state.onSessionDisconnected(
                handedOver = false,
                uiForeground = true,
                recoveryPath = "/containers",
                nowMs = 1_000L,
            ),
        )
        assertFalse(state.hasPendingOrActive)

        // Disconnect while backgrounded/paused defers reload until foreground entry.
        assertEquals(
            BackendRecoveryState.Action.DEFERRED,
            state.onSessionDisconnected(
                handedOver = true,
                uiForeground = false,
                recoveryPath = "/settings/docker?tab=1#registry",
                nowMs = 1_000L,
            ),
        )
        assertTrue(state.hasPendingOrActive)
        assertNull(state.consumeRecoveryPath())

        // Foreground entry launches reload once and captures the relative recovery route.
        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.onForeground(
                handedOver = true,
                uiForeground = true,
                sessionDead = true,
                recoveryPath = "/settings/docker?tab=1#registry",
                nowMs = 2_000L,
            ),
        )
        assertTrue(state.hasPendingOrActive)
        assertEquals("/settings/docker?tab=1#registry", state.consumeRecoveryPath())
        assertNull(state.consumeRecoveryPath())

        // Cascading disconnect/schedule while active deduplicates cleanly.
        assertEquals(
            BackendRecoveryState.Action.ALREADY_ACTIVE,
            state.onSessionDisconnected(
                handedOver = true,
                uiForeground = true,
                recoveryPath = "/images",
                nowMs = 2_100L,
            ),
        )
        assertEquals(
            BackendRecoveryState.Action.ALREADY_ACTIVE,
            state.scheduleRecovery(
                handedOver = true,
                uiForeground = true,
                recoveryPath = "/images",
                nowMs = 2_200L,
            ),
        )

        // Completing reload clears active state; cancel clears pending & stored route.
        state.onRecoveryFinished()
        assertFalse(state.hasPendingOrActive)
        state.onSessionDisconnected(
            handedOver = true,
            uiForeground = false,
            recoveryPath = "/volumes",
            nowMs = 2_500L,
        )
        assertTrue(state.hasPendingOrActive)
        state.cancel()
        assertFalse(state.hasPendingOrActive)
        assertNull(state.consumeRecoveryPath())
    }

    @Test
    fun recoveryBudgetCapsCrashLoopAndResetsAfterManualResetOrStableWindow() {
        val state = BackendRecoveryState()

        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/a", nowMs = 1_000L),
        )
        state.onRecoveryFinished()

        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/b", nowMs = 2_000L),
        )
        state.onRecoveryFinished()

        // 3rd rapid crash within 30s stability window exhausts budget and drops pending path.
        assertEquals(
            BackendRecoveryState.Action.BUDGET_EXHAUSTED,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/c", nowMs = 3_000L),
        )
        assertFalse(state.hasPendingOrActive)
        assertNull(state.consumeRecoveryPath())

        // Manual retry resets budget immediately.
        state.resetBudget()
        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/d", nowMs = 4_000L),
        )
        state.onRecoveryFinished()
        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/e", nowMs = 5_000L),
        )
        state.onRecoveryFinished()

        // After >= 30s stability window, budget replenishes automatically.
        assertEquals(
            BackendRecoveryState.Action.START_RELOAD,
            state.scheduleRecovery(handedOver = true, uiForeground = true, "/f", nowMs = 40_000L),
        )
        state.onRecoveryFailed()
        assertNull(state.consumeRecoveryPath())
        state.onRecoveryFinished()
    }

    @Test
    fun sessionRefreshCoordinatorCoalescesConcurrentCallersAndRetriesAfterFailure() = runBlocking {
        val coordinator = DashboardShellActions.SessionRefreshCoordinator()
        val calls = AtomicInteger(0)
        val gate = CompletableDeferred<Unit>()

        val jobs = List(8) {
            async {
                coordinator.runSingleFlight {
                    calls.incrementAndGet()
                    gate.await()
                    true
                }
            }
        }
        repeat(10) { yield() }
        assertEquals(1, calls.get())
        gate.complete(Unit)
        assertTrue(jobs.awaitAll().all { it })
        assertEquals(1, calls.get())

        // Failed refresh does not advance epoch, so the next caller executes again.
        assertFalse(coordinator.runSingleFlight { false })
        assertTrue(
            coordinator.runSingleFlight {
                calls.incrementAndGet()
                true
            },
        )
        assertEquals(2, calls.get())
    }
}
