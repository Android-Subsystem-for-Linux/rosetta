package com.github.asl.sys.graphics.client

import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Surface
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.sys.graphics.DisplayMetrics
import com.github.asl.sys.graphics.GraphicsControl
import com.github.asl.sys.graphics.GraphicsControlBinder
import com.github.asl.sys.graphics.GraphicsSessionListener
import com.github.asl.sys.graphics.GraphicsSessionListenerBinder
import com.github.asl.sys.graphics.GraphicsSockets
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Manages the shared [SupervisorClient] lease, `graphics:<containerId>` endpoint discovery,
 * generation-guarded surface attach/detach, `SOCK_SEQPACKET` input channel opening, and
 * [GraphicsControl] IPC for [DisplayClient].
 */
internal class DisplayConnection(
    private val activity: DisplayActivity,
    private val scope: CoroutineScope,
    private val containerId: String,
    initialScale: Float,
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

    private data class SurfaceAttachment(
        val surface: Surface,
        val width: Int,
        val height: Int,
        val generation: Long = NO_GENERATION,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private val displayManager = activity.getSystemService(DisplayManager::class.java)
    private var displayListenerRegistered = false
    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit

        override fun onDisplayRemoved(displayId: Int) = Unit

        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY) return
            val current = surfaceAttachment ?: return
            if (current.width <= 0 || current.height <= 0) return
            val refreshMhz = displayRefreshMhz()
            val (physW, physH) = physicalSizeMm(current.width, current.height)
            send { it.updateDisplayMetrics(refreshMhz, physW, physH) }
        }
    }

    @Volatile
    private var connectionPhase: ConnectionPhase = ConnectionPhase.Disconnected

    private var supervisorLease: SupervisorClient.Lease? = null
    private var supervisorObserveJob: Job? = null
    private var connectJob: Job? = null
    private var attachSurfaceJob: Job? = null
    private var surfaceAttachment: SurfaceAttachment? = null
    private var currentScale = initialScale
    private var lastSafeArea = EdgeInsets(top = 0, bottom = 0, left = 0, right = 0)

    private val endpoint: GraphicsControl?
        get() = (connectionPhase as? ConnectionPhase.Connected)?.endpoint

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
        if (!displayListenerRegistered && displayManager != null) {
            displayManager.registerDisplayListener(displayListener, mainHandler)
            displayListenerRegistered = true
        }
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

    fun onSurfaceAvailable(surface: Surface, width: Int, height: Int): Boolean {
        val previous = surfaceAttachment
        if (previous != null &&
            previous.surface === surface &&
            previous.width == width &&
            previous.height == height &&
            previous.generation != NO_GENERATION
        ) {
            return false
        }
        val sizeChanged = previous == null || previous.width != width || previous.height != height
        surfaceAttachment = SurfaceAttachment(surface = surface, width = width, height = height)
        attachCurrentSurface()
        return sizeChanged
    }

    /**
     * Synchronously detaches the remote surface inside `SurfaceHolder.Callback.surfaceDestroyed`
     * so `GraphicsService` releases its cross-process `ANativeWindow` before Android tears it down.
     */
    fun detachSurfaceBlocking() {
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        val previous = surfaceAttachment
        surfaceAttachment = null
        val target = endpoint ?: return
        val generation = previous?.generation ?: NO_GENERATION
        if (generation != NO_GENERATION) {
            runBlocking(Dispatchers.IO) {
                detachRemoteSurface(target, generation)
            }
        }
    }

    /** Non-blocking surface detach for asynchronous surface-slot null emissions. */
    suspend fun onSurfaceDestroyed() {
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        val previous = surfaceAttachment
        surfaceAttachment = null
        val target = endpoint ?: return
        val generation = previous?.generation ?: NO_GENERATION
        if (generation != NO_GENERATION) {
            detachRemoteSurface(target, generation)
        }
    }

    fun reattachIfNeeded() {
        val current = surfaceAttachment ?: return
        if (endpoint != null && current.generation == NO_GENERATION) {
            attachCurrentSurface()
        }
    }

    fun updateScale(scale: Float) {
        currentScale = scale
        send { it.updateScale(scale) }
    }

    fun updateSafeArea(insets: EdgeInsets) {
        lastSafeArea = insets
        send { it.updateSafeArea(insets.top, insets.bottom, insets.left, insets.right) }
    }

    fun setViewport(zoom: Float, panX: Float, panY: Float) =
        send { it.setViewport(zoom, panX, panY) }

    fun setImeOcclusion(bottomFraction: Float) = send { it.setImeOcclusion(bottomFraction) }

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
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        if (displayListenerRegistered && displayManager != null) {
            displayManager.unregisterDisplayListener(displayListener)
            displayListenerRegistered = false
        }
        detachEndpoint(nextPhase = ConnectionPhase.Disconnected)
        surfaceAttachment = null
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
            // Push the latest safe area on Main after `connectionPhase` becomes Connected so any
            // update from `DisplayEdgeTracker` during IO setup cannot be lost.
            val insets = lastSafeArea
            send { it.updateSafeArea(insets.top, insets.bottom, insets.left, insets.right) }
            client.onDisplayStateChanged(initialState)
            client.onConnectionAttached(channel)
            client.onUnavailableChanged(null)
            attachCurrentSurface()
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
        val candidates = GraphicsSockets.employeeNameCandidates(containerId)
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
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        val previous = connectionPhase
        connectionPhase = nextPhase
        val connected = previous as? ConnectionPhase.Connected
        if (connected != null) {
            connected.deathHandle.close()
            client.onConnectionDetached()
            val currentSurface = surfaceAttachment
            val detachGen = if (
                currentSurface != null &&
                currentSurface.generation != NO_GENERATION
            ) {
                surfaceAttachment = currentSurface.copy(generation = NO_GENERATION)
                currentSurface.generation
            } else {
                NO_GENERATION
            }
            detachScope.launch {
                runCatching { connected.endpoint.unregisterListener(listener) }.onFailure {}
                if (detachGen != NO_GENERATION) {
                    detachRemoteSurface(connected.endpoint, detachGen)
                }
            }
        }
        if (notifyUnavailable != null) {
            client.onUnavailableChanged(notifyUnavailable)
        }
    }

    private suspend fun detachRemoteSurface(target: GraphicsControl, generation: Long) {
        try {
            withTimeoutOrNull(DETACH_TIMEOUT) {
                target.detachSurface(generation)
            }
        } catch (error: RemoteException) {
            Log.w(TAG, "detachSurface failed (generation=$generation)", error)
        }
    }

    private fun attachCurrentSurface() {
        val current = surfaceAttachment ?: return
        val target = endpoint ?: return
        if (!current.surface.isValid || current.width <= 0 || current.height <= 0) return
        val gen = surfaceGeneration.incrementAndGet()
        surfaceAttachment = current.copy(generation = gen)
        val refreshMhz = displayRefreshMhz()
        val scale = currentScale
        val (physW, physH) = physicalSizeMm(current.width, current.height)
        attachSurfaceJob?.cancel()
        attachSurfaceJob = scope.launch {
            try {
                target.attachSurface(
                    current.surface,
                    current.width,
                    current.height,
                    refreshMhz,
                    scale,
                    physW,
                    physH,
                    gen,
                )
            } catch (error: RemoteException) {
                Log.w(TAG, "attachSurface failed (generation=$gen)", error)
            }
        }
    }

    private fun displayRefreshMhz(): Int {
        val hz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.display?.mode?.refreshRate ?: 60f
        } else {
            @Suppress("DEPRECATION") // Activity.display requires API 30.
            val d = activity.windowManager.defaultDisplay
            d?.mode?.refreshRate ?: d?.refreshRate ?: 60f
        }
        return DisplayMetrics.refreshRateMilliHz(hz)
    }

    private fun physicalSizeMm(widthPx: Int, heightPx: Int): Pair<Int, Int> =
        DisplayMetrics.physicalSizeMm(widthPx, heightPx, activity.resources.displayMetrics)

    private companion object {
        const val TAG = "DisplayConnection"
        const val NO_GENERATION = -1L
        const val DISCOVERY_ATTEMPTS = 80
        val DISCOVERY_POLL = 100.milliseconds
        val DETACH_TIMEOUT = 150.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
        val detachScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    }
}
