package com.github.asl.sys.display.client

import android.content.Context
import android.hardware.display.DisplayManager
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
import com.github.asl.sys.display.DisplayControl
import com.github.asl.sys.display.DisplayControlBinder
import com.github.asl.sys.display.DisplayMetrics
import com.github.asl.sys.display.DisplaySessionListener
import com.github.asl.sys.display.DisplaySessionListenerBinder
import com.github.asl.sys.display.DisplaySockets
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Manages the `Boss` lease, `display:<containerId>` endpoint discovery, generation-guarded surface
 * attach/detach, `SOCK_SEQPACKET` input channel opening, and [DisplayControl] IPC for a display
 * client session.
 */
class DisplaySessionClient(
    private val context: Context,
    private val bossConnector: BossConnector,
    private val scope: CoroutineScope,
    private val cleanupScope: CoroutineScope,
    private val containerId: String,
    private val refreshMhzProvider: () -> Int,
    private val callbacks: Callbacks,
) : AutoCloseable {
    fun interface BossConnector {
        fun acquire(): BossLease
    }

    interface BossLease : AutoCloseable {
        val state: Flow<BossState>

        fun retry()
    }

    sealed interface BossState {
        data object Disconnected : BossState

        data object Connecting : BossState

        data object Reconnecting : BossState

        data class Connected(val boss: Boss) : BossState

        data class Failed(val bindingDied: Boolean) : BossState
    }

    enum class UnavailableReason {
        BIND_FAILED,
        NOT_FOUND,
        DISCONNECTED,
    }

    interface Callbacks {
        /**
         * Invoked once connected to the display employee. If [inputChannel] is non-null, ownership
         * transfers to the callee (which must attach or close it).
         */
        fun onEndpointConnected(inputChannel: ParcelFileDescriptor?)

        fun onEndpointDisconnected()

        fun onStateChanged(state: DisplayState)

        fun onUnavailable(reason: UnavailableReason?)

        fun onClipboardChanged(mimeType: String, data: ByteArray)

        fun onManualImeToggle(show: Boolean)
    }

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
    private val displayManager = context.getSystemService(DisplayManager::class.java)
    private var displayListenerRegistered = false
    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit

        override fun onDisplayRemoved(displayId: Int) = Unit

        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY) return
            val current = surfaceAttachment ?: return
            if (current.width <= 0 || current.height <= 0) return
            val refreshMhz = refreshMhzProvider()
            val (physW, physH) = physicalSizeMm(current.width, current.height)
            send { it.updateDisplayMetrics(refreshMhz, physW, physH) }
        }
    }

    @Volatile
    private var connectionPhase: ConnectionPhase = ConnectionPhase.Disconnected

    private var bossLease: BossLease? = null
    private var bossObserveJob: Job? = null
    private var connectJob: Job? = null
    private var surfaceAttachment: SurfaceAttachment? = null
    private var currentScale = 2.0f
    private var lastSafeInsets = SafeInsets()

    private val endpoint: DisplayControl?
        get() = (connectionPhase as? ConnectionPhase.Connected)?.endpoint

    private val listener = DisplaySessionListenerBinder.bind(
        object : DisplaySessionListener {
            override fun onStateChanged(state: DisplayState) {
                scope.launch { callbacks.onStateChanged(state) }
            }

            override fun onClipboardChanged(mimeType: String, data: ByteArray) {
                scope.launch { callbacks.onClipboardChanged(mimeType, data) }
            }

            override fun onManualImeToggle(show: Boolean) {
                scope.launch { callbacks.onManualImeToggle(show) }
            }
        },
    )

    fun start(initialScale: Float) {
        currentScale = initialScale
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
        val previous = surfaceAttachment
        surfaceAttachment = null
        val target = endpoint ?: return
        val generation = previous?.generation ?: NO_GENERATION
        if (generation != NO_GENERATION) {
            runBlocking {
                detachRemoteSurface(target, generation)
            }
        }
    }

    /** Non-blocking surface detach for asynchronous surface-slot null emissions. */
    suspend fun onSurfaceDestroyed() {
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

    fun updateSafeInsets(insets: SafeInsets) {
        lastSafeInsets = insets
        send { it.updateSafeInsets(insets.top, insets.bottom, insets.left, insets.right) }
    }

    fun setViewport(zoom: Float, panX: Float, panY: Float) {
        send { it.setViewport(zoom, panX, panY) }
    }

    fun setImeOcclusion(bottomFraction: Float) {
        send { it.setImeOcclusion(bottomFraction) }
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
        bossObserveJob?.cancel()
        bossObserveJob = null
        connectJob?.cancel()
        connectJob = null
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
        val lease = bossConnector.acquire()
        bossLease = lease
        connectionPhase = ConnectionPhase.Binding
        bossObserveJob = scope.launch {
            lease.state.collect(::handleBossState)
        }
    }

    private fun handleBossState(state: BossState) {
        when (state) {
            BossState.Connecting -> if (connectionPhase is ConnectionPhase.Disconnected) {
                connectionPhase = ConnectionPhase.Binding
            }

            is BossState.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(state.boss))
                discover(state.boss)
            }

            BossState.Disconnected -> resetBoss(ConnectionPhase.Disconnected, null)

            BossState.Reconnecting ->
                resetBoss(ConnectionPhase.Binding, UnavailableReason.DISCONNECTED)

            is BossState.Failed -> resetBoss(
                ConnectionPhase.Disconnected,
                if (state.bindingDied) {
                    UnavailableReason.DISCONNECTED
                } else {
                    UnavailableReason.BIND_FAILED
                },
            )
        }
    }

    private fun resetBoss(nextPhase: ConnectionPhase, reason: UnavailableReason?) {
        connectJob?.cancel()
        connectJob = null
        detachEndpoint(nextPhase = nextPhase, notifyUnavailable = reason)
    }

    private fun discover(boss: Boss) {
        connectJob?.cancel()
        callbacks.onUnavailable(null)
        connectJob = scope.launch {
            val found = findDisplayWithRetry(boss)
            if (found == null) {
                if ((connectionPhase as? ConnectionPhase.Bound)?.boss === boss) {
                    callbacks.onUnavailable(UnavailableReason.NOT_FOUND)
                }
                return@launch
            }
            attachDiscoveredEndpoint(boss, found)
        }
    }

    private fun attachDiscoveredEndpoint(boss: Boss, found: DisplayControl) {
        val binder = BinderRpc.binderOf(found)
        var pfd: ParcelFileDescriptor? = null
        var handedOff = false
        var deathHandle: DeathHandle? = null
        try {
            deathHandle = binder.linkDeathHandle {
                scope.launch {
                    val active = connectionPhase as? ConnectionPhase.Connected ?: return@launch
                    if (active.endpoint === found) {
                        Log.w(TAG, "Display endpoint process died for container=$containerId")
                        detachEndpoint(
                            nextPhase = ConnectionPhase.Bound(active.boss),
                            notifyUnavailable = UnavailableReason.DISCONNECTED,
                        )
                    }
                }
            }
            found.registerListener(listener)
            if ((connectionPhase as? ConnectionPhase.Bound)?.boss !== boss) {
                runCatching { found.unregisterListener(listener) }.onFailure {}
                return
            }
            val ownedHandle = deathHandle
            deathHandle = null
            connectionPhase = ConnectionPhase.Connected(
                boss = boss,
                endpoint = found,
                deathHandle = ownedHandle,
            )
            pfd = runCatching { found.openInputChannel() }.getOrNull()
            found.updateSafeInsets(
                lastSafeInsets.top,
                lastSafeInsets.bottom,
                lastSafeInsets.left,
                lastSafeInsets.right,
            )
            val initialState = found.state()
            if ((connectionPhase as? ConnectionPhase.Connected)?.endpoint !== found) {
                return
            }
            callbacks.onStateChanged(initialState)
            val channel = pfd
            pfd = null
            handedOff = true
            callbacks.onEndpointConnected(channel)
            callbacks.onUnavailable(null)
            attachCurrentSurface()
        } catch (error: RemoteException) {
            Log.w(TAG, "Display endpoint disconnected during attach", error)
            detachEndpoint(
                nextPhase = ConnectionPhase.Bound(boss),
                notifyUnavailable = UnavailableReason.DISCONNECTED,
            )
        } finally {
            if (!handedOff) {
                runCatching { pfd?.close() }.onFailure {}
                val current = connectionPhase as? ConnectionPhase.Connected
                if (current != null && current.endpoint === found) {
                    detachEndpoint(nextPhase = ConnectionPhase.Bound(current.boss))
                } else {
                    deathHandle?.close()
                }
            }
        }
    }

    private suspend fun findDisplayWithRetry(boss: Boss): DisplayControl? {
        val candidates = DisplaySockets.employeeNameCandidates(containerId)
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val foundBinder = runCatching { boss.find(name) }.getOrNull()?.endpoint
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
        notifyUnavailable: UnavailableReason? = null,
    ) {
        val previous = connectionPhase
        connectionPhase = nextPhase
        val connected = previous as? ConnectionPhase.Connected
        if (connected != null) {
            connected.deathHandle.close()
            callbacks.onEndpointDisconnected()
            runCatching { connected.endpoint.unregisterListener(listener) }.onFailure {}
            val currentSurface = surfaceAttachment
            if (currentSurface != null && currentSurface.generation != NO_GENERATION) {
                surfaceAttachment = currentSurface.copy(generation = NO_GENERATION)
                cleanupScope.launch {
                    detachRemoteSurface(connected.endpoint, currentSurface.generation)
                }
            }
        }
        if (notifyUnavailable != null) {
            callbacks.onUnavailable(notifyUnavailable)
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
        val refreshMhz = refreshMhzProvider()
        val scale = currentScale
        val (physW, physH) = physicalSizeMm(current.width, current.height)
        scope.launch {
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

    private fun physicalSizeMm(widthPx: Int, heightPx: Int): Pair<Int, Int> =
        DisplayMetrics.physicalSizeMm(widthPx, heightPx, context.resources.displayMetrics)

    private companion object {
        const val TAG = "DisplaySessionClient"
        const val NO_GENERATION = -1L
        const val DISCOVERY_ATTEMPTS = 80
        val DISCOVERY_POLL = 100.milliseconds
        val DETACH_TIMEOUT = 150.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
    }
}
