package com.github.asl.rosetta.dashboard

import android.util.Log
import com.github.asl.rosetta.webui.WebUiClient
import io.grpc.Status
import io.grpc.StatusException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Coordinates `:webui` death recovery and single-flight local session cookie refresh for
 * [DashboardHost], gating restore transitions on foreground visibility while keeping
 * `handedOver = true` so `DashboardRestoreScreen` dismisses via `onPainted()`.
 */
internal class DashboardBackendRecovery(
    private val mainScope: CoroutineScope,
    private val mainDispatcher: CoroutineDispatcher = Dispatchers.Main.immediate,
    private val isHandedOver: () -> Boolean,
    private val isUiStarted: () -> Boolean,
    private val activeSession: () -> DashboardHost.Session?,
    private val isSessionAlive: (DashboardHost.Session) -> Boolean = { it.isAlive() },
    private val currentLastUrl: () -> String?,
    private val onPrepareRecovery: () -> Unit,
    private val reloadDashboard: suspend () -> Unit,
    private val onRecoveryFailed: (Exception) -> Unit,
    private val mintCookies: suspend (DashboardHost.Session) -> List<String> = {
        it.webUi.mintLocalSession()
    },
    private val syncCookies: (origin: String, cookies: List<String>) -> Boolean,
) {
    private val sessionRefresher = DashboardShellActions.SessionRefreshCoordinator()
    private var backendRecoveryPending = false
    private var pendingRecoveryPath: String? = null
    private var recoveryJob: Job? = null

    val hasPendingOrActiveRecovery: Boolean
        get() = backendRecoveryPending || recoveryJob?.isActive == true

    fun consumeRecoveryPath(): String? = pendingRecoveryPath.also { pendingRecoveryPath = null }

    fun cancel() {
        recoveryJob?.cancel()
        recoveryJob = null
        backendRecoveryPending = false
        pendingRecoveryPath = null
    }

    fun onWebUiStateChanged(state: WebUiClient.State) {
        if (!isHandedOver() || recoveryJob?.isActive == true) return
        val session = activeSession() ?: return
        val disconnected = state !is WebUiClient.State.Connected ||
            state.control !== session.webUi ||
            !isSessionAlive(session)
        if (disconnected) scheduleRecovery()
    }

    /** Returns true when backend recovery is already running or started on foreground entry. */
    fun maybeRecoverOnForeground(): Boolean {
        if (!isHandedOver()) return false
        if (recoveryJob?.isActive == true) return true
        val session = activeSession()
        val dead = backendRecoveryPending || (session != null && !isSessionAlive(session))
        if (!dead) return false
        if (!isUiStarted()) {
            backendRecoveryPending = true
            return false
        }
        recoverBackend()
        return true
    }

    fun scheduleRecovery(): Job? {
        if (!isHandedOver()) return null
        recoveryJob?.takeIf { it.isActive }?.let { return it }
        if (!isUiStarted()) {
            backendRecoveryPending = true
            return null
        }
        return recoverBackend()
    }

    private fun recoverBackend(): Job? {
        if (!isHandedOver()) return null
        recoveryJob?.takeIf { it.isActive }?.let { return it }
        backendRecoveryPending = false
        pendingRecoveryPath = DashboardShellActions.extractRecoveryPath(currentLastUrl())
        onPrepareRecovery()
        val job = mainScope.launch {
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
            }
        }
        recoveryJob = job
        return job
    }

    private fun failRecovery(error: Exception) {
        Log.e(TAG, "WebUI backend recovery failed", error)
        pendingRecoveryPath = null
        onRecoveryFailed(error)
    }

    suspend fun refreshLocalSession() {
        var recoveryToAwait: Job? = null
        val refreshed = sessionRefresher.runSingleFlight {
            val session = withContext(mainDispatcher) {
                activeSession()?.takeIf(isSessionAlive)
            }
            if (session == null) {
                recoveryToAwait = withContext(mainDispatcher) { scheduleRecovery() }
                return@runSingleFlight false
            }
            val cookies = try {
                mintCookies(session)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                if (!isSessionAlive(session)) {
                    Log.w(TAG, "WebUI died during session refresh; scheduling recovery", error)
                    recoveryToAwait = withContext(mainDispatcher) { scheduleRecovery() }
                    return@runSingleFlight false
                }
                throw error
            }
            withContext(mainDispatcher) {
                if (activeSession() !== session) return@withContext false
                syncCookies(session.origin, cookies)
            }
        }
        if (refreshed) return
        val job = recoveryToAwait ?: withContext(mainDispatcher) {
            recoveryJob?.takeIf { it.isActive }
        }
        job?.join()
        throw StatusException(Status.UNAVAILABLE.withDescription("WebUI session recovering"))
    }

    private companion object {
        const val TAG = "DashboardHost"
    }
}
