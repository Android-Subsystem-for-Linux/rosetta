package com.github.asl.sys.display.client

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
import com.github.asl.parcel.display.DisplayState
import com.github.asl.process.Boss
import com.github.asl.process.BossClient
import com.github.asl.sys.display.DisplayControl
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplayMetrics
import com.github.asl.sys.display.DisplaySessionListener
import com.github.asl.sys.display.DisplaySessionListenerBinder
import com.github.asl.sys.display.DisplaySockets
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
 * Manages the shared [BossClient] lease, `display:<containerId>` endpoint discovery,
 * generation-guarded surface attach/detach, `SOCK_SEQPACKET` input channel opening, and
 * [DisplayControl] IPC for [DisplayClient].
 */
internal class DisplayConnection(
    private val activity: DisplayActivity,
    private val bossClient: BossClient,
    private val scope: CoroutineScope,
    private val containerId: String,
    initialScale: Float,
    private val client: DisplayClient,
) : AutoCloseable {
    private sealed interface ConnectionPhase {
        data object Disconnected : ConnectionPhase

        data object Binding : ConnectionPhase

        data class Bound(val boss: Boss) : ConnectionPhase

        data class Connected(
            val boss: Boss,
            val endpoint: DisplayControl,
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

    private var bossLease: BossClient.Lease? = null
    private var bossObserveJob: Job? = null
    private var connectJob: Job? = null
    private var attachSurfaceJob: Job? = null
    private var surfaceAttachment: SurfaceAttachment? = null
    private var currentScale = initialScale
    private var lastSafeArea = EdgeInsets(top = 0, bottom = 0, left = 0, right = 0)

    private val endpoint: DisplayControl?
        get() = (connectionPhase as? ConnectionPhase.Connected)?.endpoint

    private val listener = DisplaySessionListenerBinder.bind(
        object : DisplaySessionListener {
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
        bindBoss()
    }

    fun retry() {
        val boss = when (val phase = connectionPhase) {
            ConnectionPhase.Disconnected -> {
                bossLease?.retry() ?: bindBoss()
                return
            }

            ConnectionPhase.Binding -> {
                bossLease?.retry()
                return
            }

            is ConnectionPhase.Bound -> phase.boss

            is ConnectionPhase.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(phase.boss))
                phase.boss
            }
        }
        if (BinderRpc.binderOf(boss).isBinderAlive) discover(boss) else bossLease?.retry()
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
     * so `DisplayTrade` releases its cross-process `ANativeWindow` before Android tears it down.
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
        bossObserveJob?.cancel()
        bossObserveJob = null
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
        bossLease?.close()
        bossLease = null
    }

    private inline fun send(block: (DisplayControl) -> Unit) {
        val target = endpoint ?: return
        try {
            block(target)
        } catch (_: RemoteException) {
        }
    }

    private fun bindBoss() {
        if (bossLease != null) return
        val lease = bossClient.acquire(startForeground = false)
        bossLease = lease
        connectionPhase = ConnectionPhase.Binding
        bossObserveJob = scope.launch {
            lease.state.collect(::handleBossState)
        }
    }

    private fun handleBossState(state: BossClient.State) {
        when (state) {
            BossClient.State.Connecting -> if (connectionPhase is ConnectionPhase.Disconnected) {
                connectionPhase = ConnectionPhase.Binding
            }

            is BossClient.State.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(state.boss))
                discover(state.boss)
            }

            BossClient.State.Disconnected -> resetBoss(ConnectionPhase.Disconnected, null)

            BossClient.State.Reconnecting ->
                resetBoss(ConnectionPhase.Binding, DisplayClient.UnavailableReason.DISCONNECTED)

            is BossClient.State.Failed -> resetBoss(
                ConnectionPhase.Disconnected,
                if (state.failure == BossClient.Failure.BINDING_DIED) {
                    DisplayClient.UnavailableReason.DISCONNECTED
                } else {
                    DisplayClient.UnavailableReason.BIND_FAILED
                },
            )
        }
    }

    private fun resetBoss(nextPhase: ConnectionPhase, reason: DisplayClient.UnavailableReason?) {
        connectJob?.cancel()
        connectJob = null
        detachEndpoint(nextPhase = nextPhase, notifyUnavailable = reason)
    }

    private fun discover(boss: Boss) {
        connectJob?.cancel()
        client.onUnavailableChanged(null)
        connectJob = scope.launch {
            val found = findDisplayWithRetry(boss)
            if (found == null) {
                if ((connectionPhase as? ConnectionPhase.Bound)?.boss === boss) {
                    client.onUnavailableChanged(DisplayClient.UnavailableReason.NOT_FOUND)
                }
                return@launch
            }
            attachDiscoveredEndpoint(boss, found)
        }
    }

    private suspend fun attachDiscoveredEndpoint(boss: Boss, found: DisplayControl) {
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
                                nextPhase = ConnectionPhase.Bound(active.boss),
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
            if ((connectionPhase as? ConnectionPhase.Bound)?.boss !== boss) {
                return
            }
            val ownedHandle = checkNotNull(deathHandle)
            deathHandle = null
            val channel = pfd
            pfd = null
            connectionPhase = ConnectionPhase.Connected(
                boss = boss,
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
            if ((connectionPhase as? ConnectionPhase.Bound)?.boss === boss) {
                client.onUnavailableChanged(DisplayClient.UnavailableReason.DISCONNECTED)
            }
        } catch (error: IllegalStateException) {
            Log.w(TAG, "Display endpoint unavailable during attach", error)
            if ((connectionPhase as? ConnectionPhase.Bound)?.boss === boss) {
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

    private suspend fun findDisplayWithRetry(boss: Boss): DisplayControl? {
        val candidates = DisplaySockets.employeeNameCandidates(containerId)
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val foundBinder = try {
                    boss.find(name)?.endpoint
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Throwable) {
                    null
                }
                if (foundBinder != null) {
                    return DisplayControlBinder.asClient(foundBinder)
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

    private suspend fun detachRemoteSurface(target: DisplayControl, generation: Long) {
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
