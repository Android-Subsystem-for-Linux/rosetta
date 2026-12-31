package com.github.asl.rosetta.dashboard

import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.rosetta.webui.WebUiClient
import io.grpc.Status
import io.grpc.StatusException
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Coordinates `:webui` death recovery and single-flight local session cookie refresh for
 * [DashboardHost], delegating foreground gating, budget caps, and route preservation to
 * [BackendRecoveryState].
 */
internal class DashboardBackendRecovery(
    private val mainScope: CoroutineScope,
    private val isHandedOver: () -> Boolean,
    private val isUiStarted: () -> Boolean,
    private val activeSession: () -> DashboardHost.Session?,
    private val isSessionAlive: (DashboardHost.Session) -> Boolean,
    private val currentLastUrl: () -> String?,
    private val onPrepareRecovery: () -> Unit,
    private val reloadDashboard: suspend () -> Unit,
    private val onRecoveryFailed: (Exception) -> Unit,
    private val onSessionLostBeforeHandOver: (DashboardHost.Session, String) -> Unit,
    private val syncCookies: suspend (origin: String, cookies: List<String>) -> Boolean,
) {
    private val state = BackendRecoveryState()
    private val sessionRefresher = DashboardShellActions.SessionRefreshCoordinator()
    private var activeDeathHandle: DeathHandle? = null
    private var recoveryJob: Job? = null

    val hasPendingOrActiveRecovery: Boolean
        get() = state.hasPendingOrActive || recoveryJob?.isActive == true

    fun consumeRecoveryPath(): String? = state.consumeRecoveryPath()

    fun watchSession(session: DashboardHost.Session) {
        clearSessionWatch()
        if (!isSessionAlive(session)) {
            throw IOException("Dashboard backend session is no longer active")
        }
        activeDeathHandle = try {
            BinderRpc.binderOf(session.webUi).linkDeathHandle {
                mainScope.launch { onSessionBinderDied(session) }
            }
        } catch (dead: RemoteException) {
            throw IOException("Dashboard backend died before page load", dead)
        }
    }

    fun clearSessionWatch() {
        activeDeathHandle?.close()
        activeDeathHandle = null
    }

    fun resetBudget() = state.resetBudget()

    fun cancel() {
        recoveryJob?.cancel()
        recoveryJob = null
        state.cancel()
    }

    fun onWebUiStateChanged(clientState: WebUiClient.State) {
        if (recoveryJob?.isActive == true) return
        val session = activeSession() ?: return
        val disconnected = clientState !is WebUiClient.State.Connected ||
            clientState.control !== session.webUi ||
            !isSessionAlive(session)
        if (disconnected) handleSessionDisconnected(session, "WebUI state changed to $clientState")
    }

    private fun onSessionBinderDied(session: DashboardHost.Session) {
        if (recoveryJob?.isActive == true || activeSession() !== session) return
        handleSessionDisconnected(session, "WebUI binder died")
    }

    /** Returns true when backend recovery is already running or started on foreground entry. */
    fun maybeRecoverOnForeground(): Boolean {
        val session = activeSession()
        val action = state.onForeground(
            handedOver = isHandedOver(),
            uiForeground = isUiStarted(),
            sessionDead = session != null && !isSessionAlive(session),
            recoveryPath = DashboardShellActions.extractRecoveryPath(currentLastUrl()),
            nowMs = SystemClock.elapsedRealtime(),
        )
        return when (action) {
            BackendRecoveryState.Action.ALREADY_ACTIVE -> true

            BackendRecoveryState.Action.START_RELOAD -> {
                launchRecoveryReload()
                true
            }

            BackendRecoveryState.Action.BUDGET_EXHAUSTED -> {
                failRecovery(IOException("Dashboard backend restarted repeatedly"))
                false
            }

            BackendRecoveryState.Action.NONE,
            BackendRecoveryState.Action.FAIL_BOOTSTRAP,
            BackendRecoveryState.Action.DEFERRED,
            -> false
        }
    }

    fun scheduleRecovery(): Job? {
        val action = state.scheduleRecovery(
            handedOver = isHandedOver(),
            uiForeground = isUiStarted(),
            recoveryPath = DashboardShellActions.extractRecoveryPath(currentLastUrl()),
            nowMs = SystemClock.elapsedRealtime(),
        )
        return executeRecoveryAction(action)
    }

    private fun handleSessionDisconnected(session: DashboardHost.Session, reason: String) {
        clearSessionWatch()
        val action = state.onSessionDisconnected(
            handedOver = isHandedOver(),
            uiForeground = isUiStarted(),
            recoveryPath = DashboardShellActions.extractRecoveryPath(currentLastUrl()),
            nowMs = SystemClock.elapsedRealtime(),
        )
        if (action == BackendRecoveryState.Action.FAIL_BOOTSTRAP) {
            onSessionLostBeforeHandOver(session, reason)
            return
        }
        executeRecoveryAction(action)
    }

    private fun executeRecoveryAction(action: BackendRecoveryState.Action): Job? = when (action) {
        BackendRecoveryState.Action.ALREADY_ACTIVE -> recoveryJob?.takeIf { it.isActive }

        BackendRecoveryState.Action.START_RELOAD -> launchRecoveryReload()

        BackendRecoveryState.Action.BUDGET_EXHAUSTED -> {
            failRecovery(IOException("Dashboard backend restarted repeatedly"))
            null
        }

        BackendRecoveryState.Action.NONE,
        BackendRecoveryState.Action.FAIL_BOOTSTRAP,
        BackendRecoveryState.Action.DEFERRED,
        -> null
    }

    private fun launchRecoveryReload(): Job {
        onPrepareRecovery()
        val job = mainScope.launch(start = CoroutineStart.LAZY) {
            try {
                reloadDashboard()
            } catch (cancel: CancellationException) {
                if (cancel is TimeoutCancellationException) {
                    failRecovery(cancel)
                } else {
                    throw cancel
                }
            } catch (error: Exception) {
                failRecovery(error)
            } finally {
                if (recoveryJob === coroutineContext[Job]) {
                    recoveryJob = null
                    state.onRecoveryFinished()
                }
            }
        }
        recoveryJob = job
        job.start()
        return job
    }

    private fun failRecovery(error: Exception) {
        Log.e(TAG, "WebUI backend recovery failed", error)
        state.onRecoveryFailed()
        onRecoveryFailed(error)
    }

    suspend fun refreshLocalSession() {
        var recoveryToAwait: Job? = null
        val refreshed = sessionRefresher.runSingleFlight {
            val session = withContext(Dispatchers.Main.immediate) {
                activeSession()?.takeIf(isSessionAlive)
            }
            if (session == null) {
                recoveryToAwait = withContext(Dispatchers.Main.immediate) { scheduleRecovery() }
                return@runSingleFlight false
            }
            val cookies = try {
                session.webUi.mintLocalSession()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                if (!isSessionAlive(session)) {
                    Log.w(TAG, "WebUI died during session refresh; scheduling recovery", error)
                    recoveryToAwait = withContext(Dispatchers.Main.immediate) { scheduleRecovery() }
                    return@runSingleFlight false
                }
                throw error
            }
            withContext(Dispatchers.Main.immediate) {
                if (activeSession() !== session) return@withContext false
                if (!syncCookies(session.origin, cookies)) return@withContext false
                activeSession() === session && isSessionAlive(session)
            }
        }
        if (refreshed) return
        val job = recoveryToAwait ?: withContext(Dispatchers.Main.immediate) {
            recoveryJob?.takeIf { it.isActive }
        }
        job?.join()
        throw StatusException(Status.UNAVAILABLE.withDescription("WebUI session recovering"))
    }

    private companion object {
        const val TAG = "DashboardHost"
    }
}
