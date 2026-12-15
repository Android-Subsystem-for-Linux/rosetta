package com.github.rosetta.app.display

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Surface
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

    private val mainHandler = Handler(Looper.getMainLooper())
    private val displayManager = context.getSystemService(DisplayManager::class.java)
    private var displayListenerRegistered = false
    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit

        override fun onDisplayRemoved(displayId: Int) = Unit

        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY) return
            if (lastWidth <= 0 || lastHeight <= 0) return
            val refreshMhz = refreshMhzProvider()
            val (physW, physH) = physicalSizeMm(lastWidth, lastHeight)
            send { it.updateDisplayMetrics(refreshMhz, physW, physH) }
        }
    }

    private var supervisor: Supervisor? = null
    private var supervisorBound = false
    private var connectJob: Job? = null

    @Volatile
    private var endpoint: DisplayControl? = null

    private var activeGeneration = -1L
    private var lastSurface: Surface? = null
    private var lastWidth = 0
    private var lastHeight = 0
    private var currentScale = 2.0f
    private var lastSafeInsets = SafeInsets(0, 0, 0, 0)

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            supervisor = SupervisorBinder.asClient(service)
            discover()
        }

        override fun onServiceDisconnected(name: ComponentName) {
            supervisor = null
            detachEndpoint()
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
        if (supervisor == null) {
            bindSupervisor()
        } else {
            discover()
        }
    }

    fun onSurfaceAvailable(surface: Surface, width: Int, height: Int): Boolean {
        val sizeChanged = width != lastWidth || height != lastHeight
        val surfaceChanged = lastSurface !== surface || sizeChanged || activeGeneration < 0L
        lastSurface = surface
        lastWidth = width
        lastHeight = height
        if (surfaceChanged) {
            attachCurrentSurface()
        }
        return sizeChanged
    }

    fun onSurfaceDestroyed() {
        val gen = activeGeneration
        activeGeneration = -1L
        lastSurface = null
        val target = endpoint ?: return
        if (gen >= 0L) {
            runBlocking {
                try {
                    withTimeoutOrNull(DETACH_TIMEOUT) {
                        target.detachSurface(gen)
                    }
                } catch (error: RemoteException) {
                    Log.w(TAG, "detachSurface failed on surfaceDestroyed", error)
                }
            }
        }
    }

    fun reattachIfNeeded() {
        if (lastSurface != null && endpoint != null && activeGeneration < 0L) {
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

    suspend fun setClipboard(mimeType: String, data: ByteArray) {
        val target = endpoint ?: return
        try {
            target.setClipboard(mimeType, data)
        } catch (_: RemoteException) {
        }
    }

    inline fun send(block: (DisplayControl) -> Unit) {
        val target = endpoint ?: return
        try {
            block(target)
        } catch (_: RemoteException) {
        }
    }

    fun close() {
        onSurfaceDestroyed()
        connectJob?.cancel()
        connectJob = null
        if (displayListenerRegistered && displayManager != null) {
            displayManager.unregisterDisplayListener(displayListener)
            displayListenerRegistered = false
        }
        detachEndpoint()
        if (supervisorBound) {
            supervisorBound = false
            runCatching { context.unbindService(connection) }.onFailure {}
        }
    }

    private fun bindSupervisor() {
        val intent = Intent(context, SupervisorService::class.java)
        val flags = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT
        supervisorBound = context.bindService(intent, connection, flags)
        if (!supervisorBound) {
            callbacks.onUnavailable(UnavailableReason.BIND_FAILED)
        }
    }

    private fun discover() {
        connectJob?.cancel()
        callbacks.onUnavailable(null)
        connectJob = scope.launch {
            val found = findDisplayWithRetry()
            if (found == null) {
                callbacks.onUnavailable(UnavailableReason.NOT_FOUND)
                return@launch
            }
            endpoint = found
            try {
                found.registerListener(listener)
                val pfd = runCatching { found.openInputChannel() }.getOrNull()
                val fd = pfd?.detachFd()
                found.updateSafeInsets(
                    lastSafeInsets.top,
                    lastSafeInsets.bottom,
                    lastSafeInsets.left,
                    lastSafeInsets.right,
                )
                callbacks.onStateChanged(found.state())
                callbacks.onEndpointConnected(fd)
                callbacks.onUnavailable(null)
                if (lastSurface != null && lastWidth > 0 && lastHeight > 0) {
                    attachCurrentSurface()
                }
            } catch (error: RemoteException) {
                Log.w(TAG, "Display endpoint disconnected during attach", error)
                callbacks.onUnavailable(UnavailableReason.DISCONNECTED)
            }
        }
    }

    private suspend fun findDisplayWithRetry(): DisplayControl? {
        val sup = supervisor ?: return null
        val candidates = DisplaySockets.workerNameCandidates(containerId)
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val endpoint = runCatching { sup.find(name) }.getOrNull()?.endpoint
                if (endpoint != null) {
                    return DisplayControlBinder.asClient(endpoint)
                }
            }
            delay(DISCOVERY_POLL)
        }
        return null
    }

    private fun detachEndpoint() {
        val current = endpoint
        endpoint = null
        callbacks.onEndpointDisconnected()
        if (current != null) {
            runCatching { current.unregisterListener(listener) }.onFailure {}
            val gen = activeGeneration
            activeGeneration = -1L
            if (gen >= 0L) {
                scope.launch {
                    runCatching { current.detachSurface(gen) }.onFailure {}
                }
            }
        }
    }

    private fun attachCurrentSurface() {
        val surface = lastSurface ?: return
        val target = endpoint ?: return
        val width = lastWidth
        val height = lastHeight
        if (!surface.isValid || width <= 0 || height <= 0) return
        val gen = surfaceGeneration.incrementAndGet()
        activeGeneration = gen
        val refreshMhz = refreshMhzProvider()
        val scale = currentScale
        val (physW, physH) = physicalSizeMm(width, height)
        scope.launch {
            try {
                target.attachSurface(
                    surface,
                    width,
                    height,
                    refreshMhz,
                    scale,
                    physW,
                    physH,
                    gen,
                )
            } catch (error: RemoteException) {
                Log.w(TAG, "attachSurface failed", error)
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
        const val DISCOVERY_ATTEMPTS = 80
        val DISCOVERY_POLL = 100.milliseconds
        val DETACH_TIMEOUT = 150.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
    }
}
