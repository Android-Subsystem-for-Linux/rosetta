package com.github.asl.sys.graphics.client

import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.sys.graphics.GraphicsControl
import com.github.asl.sys.graphics.GraphicsControlBinder
import com.github.asl.sys.graphics.GraphicsSessionListener
import com.github.asl.sys.graphics.GraphicsSessionListenerBinder
import com.github.asl.sys.graphics.GraphicsSockets
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Manages the shared [SupervisorClient] lease, `graphics:<containerId>` endpoint discovery,
 * `SOCK_SEQPACKET` input channel opening, session listener callbacks, and [GraphicsControl] IPC
 * for [DisplayClient], delegating single-surface attachment to [DisplaySurfaceCoordinator].
 */
internal class DisplayConnection(
    activity: DisplayActivity,
    private val scope: CoroutineScope,
    private val containerId: String,
    private val containerIdPrefixes: List<String>,
    externalMonitor: ExternalDisplayMonitor,
    initialScale: Float,
    private val isProjectingExternal: () -> Boolean,
    private val client: DisplayClient,
) : AutoCloseable {
    private sealed interface ConnectionPhase {
        data object Disconnected : ConnectionPhase

        data object Binding : ConnectionPhase

        data class Bound(val supervisor: Supervisor) : ConnectionPhase

        data class Connected(
            val supervisor: Supervisor,
            val endpoint: GraphicsControl,
            val deathHandle: DeathHandle,
        ) : ConnectionPhase
    }

    @Volatile
    private var connectionPhase: ConnectionPhase = ConnectionPhase.Disconnected

    private var supervisorLease: SupervisorClient.Lease? = null
    private var supervisorObserveJob: Job? = null
    private var connectJob: Job? = null
    private var lastSafeArea = ZERO_INSETS

    private val endpoint: GraphicsControl?
        get() = (connectionPhase as? ConnectionPhase.Connected)?.endpoint

    val surfaces = DisplaySurfaceCoordinator(
        activity = activity,
        scope = scope,
        detachScope = detachScope,
        externalMonitor = externalMonitor,
        initialScale = initialScale,
        endpointProvider = { endpoint },
        isProjectingExternal = isProjectingExternal,
    )

    private val listener = GraphicsSessionListenerBinder.bind(
        object : GraphicsSessionListener {
            override fun onStateChanged(state: DisplayState) {
                scope.launch { client.onDisplayStateChanged(state) }
            }

            override fun onClipboardChanged(mimeType: String, data: ByteArray) {
                scope.launch { client.onGuestClipboardChanged(mimeType, data) }
            }

            override fun onManualImeToggle(show: Boolean) {
                scope.launch { client.onManualImeToggle(show) }
            }
        },
    )

    fun start() {
        surfaces.start()
        bindSupervisor()
    }

    fun retry() {
        val supervisor = when (val phase = connectionPhase) {
            ConnectionPhase.Disconnected -> {
                supervisorLease?.retry() ?: bindSupervisor()
                return
            }

            ConnectionPhase.Binding -> {
                supervisorLease?.retry()
                return
            }

            is ConnectionPhase.Bound -> phase.supervisor

            is ConnectionPhase.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(phase.supervisor))
                phase.supervisor
            }
        }
        if (BinderRpc.binderOf(supervisor).isBinderAlive) {
            discover(supervisor)
        } else {
            supervisorLease?.retry()
        }
    }

    fun updateSafeArea(insets: EdgeInsets) {
        lastSafeArea = insets
        val effective = if (isProjectingExternal()) ZERO_INSETS else insets
        send { it.updateSafeArea(effective.top, effective.bottom, effective.left, effective.right) }
    }

    fun setViewport(zoom: Float, panX: Float, panY: Float) =
        send { it.setViewport(zoom, panX, panY) }

    fun setImeOcclusion(bottomFraction: Float) {
        val effective = if (isProjectingExternal()) 0f else bottomFraction
        send { it.setImeOcclusion(effective) }
    }

    suspend fun setClipboard(mimeType: String, data: ByteArray): Boolean {
        val target = endpoint ?: return false
        return try {
            target.setClipboard(mimeType, data)
            true
        } catch (_: RemoteException) {
            false
        }
    }

    override fun close() {
        supervisorObserveJob?.cancel()
        supervisorObserveJob = null
        connectJob?.cancel()
        connectJob = null
        detachEndpoint(nextPhase = ConnectionPhase.Disconnected)
        surfaces.close()
        supervisorLease?.close()
        supervisorLease = null
    }

    private inline fun send(block: (GraphicsControl) -> Unit) {
        val target = endpoint ?: return
        try {
            block(target)
        } catch (_: RemoteException) {
        }
    }

    private fun bindSupervisor() {
        if (supervisorLease != null) return
        val lease = SupervisorClient.acquire(startForeground = false)
        supervisorLease = lease
        connectionPhase = ConnectionPhase.Binding
        supervisorObserveJob = scope.launch {
            lease.state.collect(::handleSupervisorState)
        }
    }

    private fun handleSupervisorState(state: SupervisorClient.State) {
        when (state) {
            SupervisorClient.State.Connecting ->
                if (connectionPhase is ConnectionPhase.Disconnected) {
                    connectionPhase = ConnectionPhase.Binding
                }

            is SupervisorClient.State.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(state.supervisor))
                discover(state.supervisor)
            }

            SupervisorClient.State.Disconnected ->
                resetSupervisor(ConnectionPhase.Disconnected, null)

            SupervisorClient.State.Reconnecting -> resetSupervisor(
                ConnectionPhase.Binding,
                DisplayClient.UnavailableReason.DISCONNECTED,
            )

            is SupervisorClient.State.Failed -> resetSupervisor(
                ConnectionPhase.Disconnected,
                if (state.failure == SupervisorClient.Failure.BINDING_DIED) {
                    DisplayClient.UnavailableReason.DISCONNECTED
                } else {
                    DisplayClient.UnavailableReason.BIND_FAILED
                },
            )
        }
    }

    private fun resetSupervisor(
        nextPhase: ConnectionPhase,
        reason: DisplayClient.UnavailableReason?,
    ) {
        connectJob?.cancel()
        connectJob = null
        detachEndpoint(nextPhase = nextPhase, notifyUnavailable = reason)
    }

    private fun discover(supervisor: Supervisor) {
        connectJob?.cancel()
        client.onUnavailableChanged(null)
        connectJob = scope.launch {
            val found = findDisplayWithRetry(supervisor)
            if (found == null) {
                if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor === supervisor) {
                    client.onUnavailableChanged(DisplayClient.UnavailableReason.NOT_FOUND)
                }
                return@launch
            }
            attachDiscoveredEndpoint(supervisor, found)
        }
    }

    private suspend fun attachDiscoveredEndpoint(supervisor: Supervisor, found: GraphicsControl) {
        val binder = BinderRpc.binderOf(found)
        var pfd: ParcelFileDescriptor? = null
        var deathHandle: DeathHandle? = null
        var listenerRegistered = false
        var handedOff = false
        try {
            val initialState = withContext(Dispatchers.IO) {
                val linked = binder.linkDeathHandle {
                    scope.launch {
                        val active = connectionPhase as? ConnectionPhase.Connected ?: return@launch
                        if (active.endpoint === found) {
                            Log.w(TAG, "Display endpoint process died for container=$containerId")
                            detachEndpoint(
                                nextPhase = ConnectionPhase.Bound(active.supervisor),
                                notifyUnavailable = DisplayClient.UnavailableReason.DISCONNECTED,
                            )
                        }
                    }
                }
                deathHandle = linked
                found.registerListener(listener)
                listenerRegistered = true
                pfd = found.openInputChannel()
                found.state()
            }
            if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor !== supervisor) {
                return
            }
            val ownedHandle = checkNotNull(deathHandle)
            deathHandle = null
            val channel = pfd
            pfd = null
            connectionPhase = ConnectionPhase.Connected(
                supervisor = supervisor,
                endpoint = found,
                deathHandle = ownedHandle,
            )
            handedOff = true
            val insets = if (isProjectingExternal()) ZERO_INSETS else lastSafeArea
            send { it.updateSafeArea(insets.top, insets.bottom, insets.left, insets.right) }
            client.onDisplayStateChanged(initialState)
            client.onConnectionAttached(channel)
            client.onUnavailableChanged(null)
            surfaces.onEndpointConnected()
        } catch (error: RemoteException) {
            Log.w(TAG, "Display endpoint disconnected during attach", error)
            if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor === supervisor) {
                client.onUnavailableChanged(DisplayClient.UnavailableReason.DISCONNECTED)
            }
        } catch (error: IllegalStateException) {
            Log.w(TAG, "Display endpoint unavailable during attach", error)
            if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor === supervisor) {
                client.onUnavailableChanged(DisplayClient.UnavailableReason.DISCONNECTED)
            }
        } finally {
            if (!handedOff) {
                runCatching { pfd?.close() }.onFailure {}
                deathHandle?.close()
                if (listenerRegistered) {
                    detachScope.launch {
                        runCatching { found.unregisterListener(listener) }.onFailure {}
                    }
                }
            }
        }
    }

    private suspend fun findDisplayWithRetry(supervisor: Supervisor): GraphicsControl? {
        val candidates = GraphicsSockets.employeeNameCandidates(
            containerId,
            prefixes = containerIdPrefixes,
        )
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val foundBinder = try {
                    supervisor.find(name)?.endpoint
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Throwable) {
                    null
                }
                if (foundBinder != null) {
                    return GraphicsControlBinder.asClient(foundBinder)
                }
            }
            delay(DISCOVERY_POLL)
        }
        return null
    }

    private fun detachEndpoint(
        nextPhase: ConnectionPhase,
        notifyUnavailable: DisplayClient.UnavailableReason? = null,
    ) {
        val previous = connectionPhase
        connectionPhase = nextPhase
        val connected = previous as? ConnectionPhase.Connected
        if (connected != null) {
            connected.deathHandle.close()
            client.onConnectionDetached()
            surfaces.onEndpointDisconnected(connected.endpoint)
            detachScope.launch {
                runCatching { connected.endpoint.unregisterListener(listener) }.onFailure {}
            }
        }
        if (notifyUnavailable != null) {
            client.onUnavailableChanged(notifyUnavailable)
        }
    }

    private companion object {
        const val TAG = "DisplayConnection"
        const val DISCOVERY_ATTEMPTS = 80
        val ZERO_INSETS = EdgeInsets(top = 0, bottom = 0, left = 0, right = 0)
        val DISCOVERY_POLL = 100.milliseconds
        val detachScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    }
}
