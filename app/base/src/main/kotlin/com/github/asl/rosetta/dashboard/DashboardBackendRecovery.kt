package com.github.asl.rosetta.dashboard

import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.rosetta.webui.WebUiClient
import com.github.asl.rosetta.webui.WebUiControl
import io.grpc.Status
import io.grpc.StatusException
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Abstraction over [WebUiClient] for deterministic JVM testing of [DashboardHost]. */
internal interface WebUiGateway {
    val state: StateFlow<WebUiClient.State>

    fun currentOrNull(): WebUiControl?

    fun isAlive(): Boolean

    fun reconnect()

    fun isBindInProgress(): Boolean = state.value.let {
        it is WebUiClient.State.Connecting || it is WebUiClient.State.Reconnecting
    }

    fun isControlCurrentAndAlive(control: WebUiControl?): Boolean = control != null &&
        BinderRpc.binderOf(control).isBinderAlive &&
        control === currentOrNull()

    object Production : WebUiGateway {
        override val state: StateFlow<WebUiClient.State>
            get() = WebUiClient.state

        override fun currentOrNull(): WebUiControl? = WebUiClient.currentOrNull()

        override fun isAlive(): Boolean = WebUiClient.isAlive()

        override fun reconnect() = WebUiClient.reconnect()
    }
}

/**
 * Caps consecutive automatic runtime recoveries within [stableWindowMs] so a crash-looping
 * `:webui` process surfaces the failure UI instead of spinning in an unbounded reload loop.
 */
internal class BackendRecoveryBudget(
    private val maxAttempts: Int = MAX_ATTEMPTS,
    private val stableWindowMs: Long = STABLE_WINDOW_MS,
    private val clockMs: () -> Long = SystemClock::elapsedRealtime,
) {
    private var attempts = 0
    private var lastAttemptAtMs = UNSET_TIMESTAMP

    fun tryAcquire(): Boolean {
        val now = clockMs()
        if (lastAttemptAtMs != UNSET_TIMESTAMP && now - lastAttemptAtMs >= stableWindowMs) {
            attempts = 0
        }
        if (attempts >= maxAttempts) return false
        attempts++
        lastAttemptAtMs = now
        return true
    }

    fun reset() {
        attempts = 0
        lastAttemptAtMs = UNSET_TIMESTAMP
    }

    private companion object {
        const val MAX_ATTEMPTS = 2
        const val STABLE_WINDOW_MS = 30_000L
        const val UNSET_TIMESTAMP = -1L
    }
}

/**
 * Coordinates `:webui` death recovery and single-flight local session cookie refresh for
 * [DashboardHost], gating restore transitions on foreground visibility while keeping
 * `handedOver = true` so `DashboardRestoreScreen` dismisses via `onPainted()`.
 */
internal class DashboardBackendRecovery(
    private val mainScope: CoroutineScope,
    private val mainDispatcher: CoroutineDispatcher = Dispatchers.Main.immediate,
    private val budget: BackendRecoveryBudget = BackendRecoveryBudget(),
    private val isHandedOver: () -> Boolean,
    private val isUiStarted: () -> Boolean,
    private val activeSession: () -> DashboardHost.Session?,
    private val isSessionAlive: (DashboardHost.Session) -> Boolean = { it.isAlive() },
    private val currentLastUrl: () -> String?,
    private val onPrepareRecovery: () -> Unit,
    private val reloadDashboard: suspend () -> Unit,
    private val onRecoveryFailed: (Exception) -> Unit,
    private val onSessionLostBeforeHandOver: ((DashboardHost.Session, String) -> Unit)? = null,
    private val mintCookies: suspend (DashboardHost.Session) -> List<String> = {
        it.webUi.mintLocalSession()
    },
    private val syncCookies: suspend (origin: String, cookies: List<String>) -> Boolean,
) {
    private val sessionRefresher = DashboardShellActions.SessionRefreshCoordinator()
    private var activeDeathHandle: DeathHandle? = null
    private var observedLifecycle: Lifecycle? = null
    private var backendRecoveryPending = false
    private var pendingRecoveryPath: String? = null
    private var recoveryJob: Job? = null

    private val lifecycleObserver = object : DefaultLifecycleObserver {
        override fun onStart(owner: LifecycleOwner) {
            maybeRecoverOnForeground()
        }
    }

    val hasPendingOrActiveRecovery: Boolean
        get() = backendRecoveryPending || recoveryJob?.isActive == true

    fun consumeRecoveryPath(): String? = pendingRecoveryPath.also { pendingRecoveryPath = null }

    fun observeLifecycle(lifecycle: Lifecycle) {
        observedLifecycle?.removeObserver(lifecycleObserver)
        observedLifecycle = lifecycle
        lifecycle.addObserver(lifecycleObserver)
    }

    fun clearObservedLifecycle() {
        observedLifecycle?.removeObserver(lifecycleObserver)
        observedLifecycle = null
    }

    fun observedLifecycleOrNull(): Lifecycle? = observedLifecycle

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

    fun resetBudget() = budget.reset()

    fun cancel() {
        recoveryJob?.cancel()
        recoveryJob = null
        backendRecoveryPending = false
        pendingRecoveryPath = null
    }

    fun onWebUiStateChanged(state: WebUiClient.State) {
        if (recoveryJob?.isActive == true) return
        val session = activeSession() ?: return
        val disconnected = state !is WebUiClient.State.Connected ||
            state.control !== session.webUi ||
            !isSessionAlive(session)
        if (disconnected) handleSessionDisconnected(session, "WebUI state changed to $state")
    }

    fun onSessionBinderDied(session: DashboardHost.Session) {
        if (recoveryJob?.isActive == true || activeSession() !== session) return
        handleSessionDisconnected(session, "WebUI binder died")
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

    private fun handleSessionDisconnected(session: DashboardHost.Session, reason: String) {
        clearSessionWatch()
        if (!isHandedOver()) {
            onSessionLostBeforeHandOver?.invoke(session, reason)
            return
        }
        scheduleRecovery()
    }

    private fun recoverBackend(): Job? {
        if (!isHandedOver()) return null
        recoveryJob?.takeIf { it.isActive }?.let { return it }
        if (!budget.tryAcquire()) {
            backendRecoveryPending = false
            pendingRecoveryPath = null
            failRecovery(IOException("Dashboard backend restarted repeatedly"))
            return null
        }
        backendRecoveryPending = false
        pendingRecoveryPath = DashboardShellActions.extractRecoveryPath(currentLastUrl())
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
                if (recoveryJob === coroutineContext[Job]) recoveryJob = null
            }
        }
        recoveryJob = job
        job.start()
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
                if (!syncCookies(session.origin, cookies)) return@withContext false
                activeSession() === session && isSessionAlive(session)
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
