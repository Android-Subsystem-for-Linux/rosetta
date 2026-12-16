package com.github.rosetta.app.display

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Surface
import com.github.rosetta.binder.BinderRpc
import com.github.rosetta.sys.display.DisplayControl
import com.github.rosetta.sys.display.DisplayControlBinder
import com.github.rosetta.sys.display.DisplaySessionListener
import com.github.rosetta.sys.display.DisplaySessionListenerBinder
import com.github.rosetta.sys.display.DisplaySockets
import com.github.rosetta.sys.display.DisplayState
import com.github.rosetta.sys.display.activity.SafeInsets
import com.github.rosetta.worker.Supervisor
import com.github.rosetta.worker.SupervisorBinder
import com.github.rosetta.worker.SupervisorService
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Manages the [SupervisorService] binding, `display:<containerId>` endpoint discovery,
 * generation-guarded surface attach/detach, `SOCK_SEQPACKET` input channel opening, and
 * [DisplayControl] IPC for [DisplayController].
 */
internal class DisplaySessionClient(
    private val context: Context,
    private val scope: CoroutineScope,
    private val cleanupScope: CoroutineScope,
    private val containerId: String,
    private val refreshMhzProvider: () -> Int,
    private val callbacks: Callbacks,
) {
    enum class UnavailableReason {
        BIND_FAILED,
        NOT_FOUND,
        DISCONNECTED,
    }

    interface Callbacks {
        fun onEndpointConnected(inputChannelFd: Int?)

        fun onEndpointDisconnected()

        fun onStateChanged(state: DisplayState)

        fun onUnavailable(reason: UnavailableReason?)

        fun onClipboardChanged(mimeType: String, data: ByteArray)

        fun onManualImeToggle(show: Boolean)
    }

    private sealed interface ConnectionPhase {
        data object Disconnected : ConnectionPhase

        data object Binding : ConnectionPhase

        data class Bound(val supervisor: Supervisor) : ConnectionPhase

        data class Connected(
            val supervisor: Supervisor,
            val endpoint: DisplayControl,
            val binder: IBinder,
            val deathRecipient: IBinder.DeathRecipient,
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

    private var connectJob: Job? = null
    private var surfaceAttachment: SurfaceAttachment? = null
    private var currentScale = 2.0f
    private var lastSafeInsets = SafeInsets(0, 0, 0, 0)

    private val endpoint: DisplayControl?
        get() = (connectionPhase as? ConnectionPhase.Connected)?.endpoint

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            val sup = SupervisorBinder.asClient(service)
            detachEndpoint(nextPhase = ConnectionPhase.Bound(sup))
            discover(sup)
        }

        override fun onServiceDisconnected(name: ComponentName) {
            connectJob?.cancel()
            connectJob = null
            detachEndpoint(
                nextPhase = ConnectionPhase.Binding,
                notifyUnavailable = UnavailableReason.DISCONNECTED,
            )
        }

        override fun onBindingDied(name: ComponentName) {
            Log.w(TAG, "Supervisor binding died for container=$containerId")
            connectJob?.cancel()
            connectJob = null
            val wasBound = connectionPhase !is ConnectionPhase.Disconnected
            detachEndpoint(
                nextPhase = ConnectionPhase.Disconnected,
                notifyUnavailable = UnavailableReason.DISCONNECTED,
            )
            if (wasBound) unbindQuietly()
        }

        override fun onNullBinding(name: ComponentName) {
            Log.w(TAG, "Supervisor returned null binding for container=$containerId")
            connectJob?.cancel()
            connectJob = null
            val wasBound = connectionPhase !is ConnectionPhase.Disconnected
            detachEndpoint(
                nextPhase = ConnectionPhase.Disconnected,
                notifyUnavailable = UnavailableReason.BIND_FAILED,
            )
            if (wasBound) unbindQuietly()
        }
    }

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
        bindSupervisor()
    }

    fun retry() {
        when (val phase = connectionPhase) {
            ConnectionPhase.Disconnected -> bindSupervisor()

            ConnectionPhase.Binding -> Unit

            is ConnectionPhase.Bound -> discover(phase.supervisor)

            is ConnectionPhase.Connected -> {
                detachEndpoint(nextPhase = ConnectionPhase.Bound(phase.supervisor))
                discover(phase.supervisor)
            }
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
     * so `DisplayRole` releases its cross-process `ANativeWindow` before Android tears it down.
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

    /** Non-blocking surface detach for asynchronous `surfaceFlow` null emissions. */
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

    suspend fun setClipboard(mimeType: String, data: ByteArray): Boolean {
        val target = endpoint ?: return false
        return try {
            target.setClipboard(mimeType, data)
            true
        } catch (_: RemoteException) {
            false
        }
    }

    fun close() {
        connectJob?.cancel()
        connectJob = null
        if (displayListenerRegistered && displayManager != null) {
            displayManager.unregisterDisplayListener(displayListener)
            displayListenerRegistered = false
        }
        val wasBound = connectionPhase !is ConnectionPhase.Disconnected
        detachEndpoint(nextPhase = ConnectionPhase.Disconnected)
        surfaceAttachment = null
        if (wasBound) unbindQuietly()
    }

    private inline fun send(block: (DisplayControl) -> Unit) {
        val target = endpoint ?: return
        try {
            block(target)
        } catch (_: RemoteException) {
        }
    }

    private fun bindSupervisor() {
        if (connectionPhase !is ConnectionPhase.Disconnected) return
        val intent = Intent(context, SupervisorService::class.java)
        val flags = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT
        if (context.bindService(intent, connection, flags)) {
            connectionPhase = ConnectionPhase.Binding
        } else {
            callbacks.onUnavailable(UnavailableReason.BIND_FAILED)
        }
    }

    private fun unbindQuietly() {
        runCatching { context.unbindService(connection) }.onFailure {}
    }

    private fun discover(supervisor: Supervisor) {
        connectJob?.cancel()
        callbacks.onUnavailable(null)
        connectJob = scope.launch {
            val found = findDisplayWithRetry(supervisor)
            if (found == null) {
                if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor === supervisor) {
                    callbacks.onUnavailable(UnavailableReason.NOT_FOUND)
                }
                return@launch
            }
            val binder = BinderRpc.binderOf(found)
            val deathRecipient = IBinder.DeathRecipient {
                scope.launch {
                    val active = connectionPhase as? ConnectionPhase.Connected ?: return@launch
                    if (active.endpoint === found) {
                        Log.w(TAG, "Display endpoint process died for container=$containerId")
                        detachEndpoint(
                            nextPhase = ConnectionPhase.Bound(active.supervisor),
                            notifyUnavailable = UnavailableReason.DISCONNECTED,
                        )
                    }
                }
            }
            var pfd: ParcelFileDescriptor? = null
            var handedOff = false
            var linked = false
            try {
                binder.linkToDeath(deathRecipient, 0)
                linked = true
                found.registerListener(listener)
                if ((connectionPhase as? ConnectionPhase.Bound)?.supervisor !== supervisor) {
                    runCatching { found.unregisterListener(listener) }.onFailure {}
                    return@launch
                }
                connectionPhase = ConnectionPhase.Connected(
                    supervisor = supervisor,
                    endpoint = found,
                    binder = binder,
                    deathRecipient = deathRecipient,
                )
                linked = false
                pfd = runCatching { found.openInputChannel() }.getOrNull()
                found.updateSafeInsets(
                    lastSafeInsets.top,
                    lastSafeInsets.bottom,
                    lastSafeInsets.left,
                    lastSafeInsets.right,
                )
                val initialState = found.state()
                if ((connectionPhase as? ConnectionPhase.Connected)?.endpoint !== found) {
                    return@launch
                }
                callbacks.onStateChanged(initialState)
                val fd = pfd?.detachFd()
                handedOff = true
                callbacks.onEndpointConnected(fd)
                callbacks.onUnavailable(null)
                attachCurrentSurface()
            } catch (error: RemoteException) {
                Log.w(TAG, "Display endpoint disconnected during attach", error)
                detachEndpoint(
                    nextPhase = ConnectionPhase.Bound(supervisor),
                    notifyUnavailable = UnavailableReason.DISCONNECTED,
                )
            } finally {
                if (!handedOff) {
                    runCatching { pfd?.close() }.onFailure {}
                    val current = connectionPhase as? ConnectionPhase.Connected
                    if (current != null && current.endpoint === found) {
                        detachEndpoint(nextPhase = ConnectionPhase.Bound(current.supervisor))
                    } else if (linked) {
                        runCatching { binder.unlinkToDeath(deathRecipient, 0) }.onFailure {}
                    }
                }
            }
        }
    }

    private suspend fun findDisplayWithRetry(supervisor: Supervisor): DisplayControl? {
        val candidates = DisplaySockets.workerNameCandidates(containerId)
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val foundBinder = runCatching { supervisor.find(name) }.getOrNull()?.endpoint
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
            runCatching {
                connected.binder.unlinkToDeath(connected.deathRecipient, 0)
            }.onFailure {}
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

    private fun physicalSizeMm(widthPx: Int, heightPx: Int): Pair<Int, Int> {
        val dm = context.resources.displayMetrics
        val fallbackDpi = dm.densityDpi.toFloat().coerceAtLeast(120f)
        val xdpi = if (dm.xdpi >= 30f && dm.xdpi.isFinite()) dm.xdpi else fallbackDpi
        val ydpi = if (dm.ydpi >= 30f && dm.ydpi.isFinite()) dm.ydpi else fallbackDpi
        val wMm = (widthPx / xdpi * 25.4f).roundToInt().coerceAtLeast(1)
        val hMm = (heightPx / ydpi * 25.4f).roundToInt().coerceAtLeast(1)
        return wMm to hMm
    }

    private companion object {
        const val TAG = "DisplaySessionClient"
        const val NO_GENERATION = -1L
        const val DISCOVERY_ATTEMPTS = 80
        val DISCOVERY_POLL = 100.milliseconds
        val DETACH_TIMEOUT = 150.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
    }
}
