package com.github.rosetta.app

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
import com.github.rosetta.sys.display.DisplayState
import com.github.rosetta.sys.display.IDisplay
import com.github.rosetta.sys.display.IDisplayListener
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.SupervisorService
import com.github.rosetta.worker.parcel.AsyncReply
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
 * generation-guarded surface attach/detach, and [IDisplay] IPC dispatch for [DisplayActivity].
 */
internal class DisplaySessionClient(
    private val context: Context,
    private val scope: CoroutineScope,
    private val containerId: String,
    private val refreshMhzProvider: () -> Int,
    private val callbacks: Callbacks,
) {
    interface Callbacks {
        fun onEndpointConnected()

        fun onStateChanged(state: DisplayState)

        fun onUnavailable(unavailable: Boolean)

        fun onClipboardChanged(mimeType: String, data: ByteArray)

        fun onPointerLockChanged(locked: Boolean)

        fun onImeStateChanged(active: Boolean)

        fun onIdleInhibitChanged(inhibited: Boolean)
    }

    private val displayManager = context.getSystemService(DisplayManager::class.java)
    private var displayListenerRegistered = false
    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit

        override fun onDisplayRemoved(displayId: Int) = Unit

        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY) return
            if (lastWidth <= 0 || lastHeight <= 0) return
            val target = endpoint ?: return
            val refreshMhz = refreshMhzProvider()
            val (physW, physH) = physicalSizeMm(lastWidth, lastHeight)
            try {
                target.updateDisplayMetrics(refreshMhz, physW, physH)
            } catch (_: RemoteException) {
            }
        }
    }

    private var supervisor: ISupervisor? = null
    private var supervisorBound = false
    private var connectJob: Job? = null

    @Volatile
    private var endpoint: IDisplay? = null

    private var activeGeneration = -1L
    private var lastSurface: Surface? = null
    private var lastWidth = 0
    private var lastHeight = 0
    private var currentScale = 2.0f

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            supervisor = ISupervisor.Stub.asInterface(service)
            discover()
        }

        override fun onServiceDisconnected(name: ComponentName) {
            supervisor = null
            detachEndpoint()
        }
    }

    private val listener = object : IDisplayListener.Stub() {
        override fun onStateChanged(state: DisplayState) = callbacks.onStateChanged(state)

        override fun onClipboardChanged(mimeType: String, data: ByteArray) =
            callbacks.onClipboardChanged(mimeType, data)

        override fun onPointerLockChanged(locked: Boolean) = callbacks.onPointerLockChanged(locked)

        override fun onImeStateChanged(
            active: Boolean,
            cursorX: Int,
            cursorY: Int,
            cursorWidth: Int,
            cursorHeight: Int,
        ) = callbacks.onImeStateChanged(active)

        override fun onIdleInhibitChanged(inhibited: Boolean) =
            callbacks.onIdleInhibitChanged(inhibited)
    }

    fun start(initialScale: Float) {
        currentScale = initialScale
        if (!displayListenerRegistered && displayManager != null) {
            displayManager.registerDisplayListener(displayListener, Handler(Looper.getMainLooper()))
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

    fun onSurfaceCreated(surface: Surface) {
        lastSurface = surface
    }

    fun onSurfaceChanged(surface: Surface, width: Int, height: Int): Boolean {
        val sizeChanged = width != lastWidth || height != lastHeight
        lastSurface = surface
        lastWidth = width
        lastHeight = height
        attachCurrentSurface()
        return sizeChanged
    }

    fun onSurfaceDestroyed() {
        val gen = activeGeneration
        activeGeneration = -1L
        lastSurface = null
        val target = endpoint ?: return
        if (gen >= 0L) {
            // SurfaceHolder.Callback.surfaceDestroyed requires the consumer to stop using the
            // Surface before returning; keep the wait bounded in case DisplayRole is unresponsive.
            runBlocking {
                try {
                    withTimeoutOrNull(DETACH_TIMEOUT) {
                        AsyncReply.awaitUnit(target) { detachSurface(gen, it) }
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
        try {
            endpoint?.updateScale(scale)
        } catch (error: RemoteException) {
            Log.w(TAG, "updateScale failed", error)
        }
    }

    inline fun send(block: (IDisplay) -> Unit) {
        val target = endpoint ?: return
        try {
            block(target)
        } catch (_: RemoteException) {
        }
    }

    fun close() {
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
            callbacks.onUnavailable(true)
        }
    }

    private fun discover() {
        connectJob?.cancel()
        callbacks.onUnavailable(false)
        connectJob = scope.launch {
            val found = findDisplayWithRetry()
            if (found == null) {
                callbacks.onUnavailable(true)
                return@launch
            }
            endpoint = found
            try {
                found.registerListener(listener)
                callbacks.onStateChanged(found.state())
                callbacks.onEndpointConnected()
                callbacks.onUnavailable(false)
                if (lastSurface != null && lastWidth > 0 && lastHeight > 0) {
                    attachCurrentSurface()
                }
            } catch (error: RemoteException) {
                Log.w(TAG, "Display endpoint disconnected during attach", error)
                callbacks.onUnavailable(true)
            }
        }
    }

    private suspend fun findDisplayWithRetry(): IDisplay? {
        val sup = supervisor ?: return null
        val candidates = listOf("display:moby:$containerId", "display:$containerId")
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val worker = runCatching {
                    AsyncReply.awaitOrNull(sup) { find(name, it) }
                }.getOrNull()
                if (worker?.endpoint != null) {
                    return IDisplay.Stub.asInterface(worker.endpoint)
                }
            }
            delay(DISCOVERY_POLL)
        }
        return null
    }

    private fun detachEndpoint() {
        val current = endpoint
        endpoint = null
        if (current != null) {
            runCatching { current.unregisterListener(listener) }.onFailure {}
            val gen = activeGeneration
            activeGeneration = -1L
            if (gen >= 0L) {
                scope.launch {
                    runCatching {
                        AsyncReply.await(current) { detachSurface(gen, it) }
                    }.onFailure {}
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
                AsyncReply.awaitUnit(target) {
                    attachSurface(
                        surface,
                        width,
                        height,
                        refreshMhz,
                        scale,
                        physW,
                        physH,
                        gen,
                        it,
                    )
                }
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
        const val DISCOVERY_ATTEMPTS = 40
        val DISCOVERY_POLL = 100.milliseconds
        val DETACH_TIMEOUT = 500.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
    }
}
