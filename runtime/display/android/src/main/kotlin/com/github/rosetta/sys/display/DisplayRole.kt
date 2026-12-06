package com.github.rosetta.sys.display

import android.os.IBinder
import android.os.RemoteCallbackList
import android.os.RemoteException
import android.util.Log
import android.view.Surface
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.StringArgument
import com.google.auto.service.AutoService
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer
import java.io.File
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Per-container host display worker running hardware EGL/GLES probing, embedded Kumquat GPU
 * hosting, native pure-Rust Wayland server (`<dir>/s/wayland-0`), and AChoreographer VSYNC
 * presentation inside an isolated Worker process.
 */
class DisplayRole(arguments: StringArgument, environment: WorkerEnvironment) :
    Role<StringArgument, IDisplay>(arguments, environment) {

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<StringArgument, IDisplay> {
        override val key = KEY
        override val argumentsType = StringArgument::class.java
        override val argumentsSerializer = StringArgument.serializer()
        override fun create(arguments: StringArgument, environment: WorkerEnvironment) =
            DisplayRole(arguments, environment)
        override fun asInterface(binder: IBinder): IDisplay = IDisplay.Stub.asInterface(binder)
    }

    private val containerId: String = arguments.value
    private val socketDir: File by lazy {
        DisplaySockets.socketDirectory(applicationContext, containerId)
    }
    private val listeners = RemoteCallbackList<IDisplayListener>()
    private val surfaceLock = Any()
    private val stateRef = AtomicReference(DisplayState())

    @Volatile
    private var nativeSession: NativeDisplaySession? = null

    private val videoHost = VideoDecoderHost()
    private var surfaceGeneration: Long = -1L

    // Keeps the container's display worker alive across Supervisor restarts while SentryRole owns it.
    override val retainSelf: Boolean = true

    override val endpoint: IDisplay = object : IDisplay.Stub() {
        override fun socketDirectory(): String = fromBinder {
            check(nativeSession != null) { "Display session unavailable for $containerId" }
            socketDir.absolutePath
        }

        override fun state(): DisplayState = stateRef.get()

        override fun attachSurface(
            surface: Surface,
            width: Int,
            height: Int,
            refreshMhz: Int,
            scale: Float,
            physWidthMm: Int,
            physHeightMm: Int,
            generation: Long,
        ) {
            try {
                synchronized(surfaceLock) {
                    val session = checkNotNull(nativeSession) {
                        "Display session unavailable for $containerId"
                    }
                    if (generation < surfaceGeneration) {
                        Log.i(
                            TAG,
                            "Ignoring stale attachSurface(gen=$generation < $surfaceGeneration)",
                        )
                        return
                    }
                    val nativeWindow = nativeWindowFromSurface(surface)
                    session.attachWindow(
                        nativeWindow,
                        width,
                        height,
                        refreshMhz,
                        scale,
                        physWidthMm,
                        physHeightMm,
                    )
                    surfaceGeneration = generation
                    updateState {
                        copy(
                            surfaceAttached = true,
                            width = width,
                            height = height,
                            refreshMhz = refreshMhz,
                        )
                    }
                }
            } finally {
                surface.release()
            }
        }

        override fun detachSurface(generation: Long) {
            synchronized(surfaceLock) {
                if (generation != surfaceGeneration) {
                    Log.i(
                        TAG,
                        "Ignoring stale detachSurface(gen=$generation != $surfaceGeneration)",
                    )
                    return
                }
                nativeSession?.detachWindow()
                updateState { copy(surfaceAttached = false) }
            }
        }

        override fun updateScale(scale: Float) {
            nativeSession?.updateScale(scale)
        }

        override fun updateDisplayMetrics(refreshMhz: Int, physWidthMm: Int, physHeightMm: Int) {
            nativeSession?.updateDisplayMetrics(refreshMhz, physWidthMm, physHeightMm)
            if (refreshMhz >= 1_000) {
                updateState { copy(refreshMhz = refreshMhz) }
            }
        }

        override fun setViewport(zoom: Float, panX: Float, panY: Float) {
            nativeSession?.setViewport(zoom, panX, panY)
        }

        override fun sendInputEvents(events: ByteArray) {
            nativeSession?.sendInputEvents(events)
        }

        override fun setClipboard(mimeType: String, data: ByteArray) {
            nativeSession?.setClipboard(mimeType, data)
        }

        override fun sendImeCommit(
            preeditText: String,
            commitText: String,
            clearPreedit: Boolean,
            deleteBefore: Int,
            deleteAfter: Int,
        ) {
            nativeSession?.sendImeCommit(
                preeditText,
                commitText,
                clearPreedit,
                deleteBefore,
                deleteAfter,
            )
        }

        override fun registerListener(listener: IDisplayListener) {
            listeners.register(listener)
            try {
                listener.onStateChanged(stateRef.get())
            } catch (_: RemoteException) {
            }
        }

        override fun unregisterListener(listener: IDisplayListener) {
            listeners.unregister(listener)
        }
    }

    override suspend fun bound() {
        withContext(Dispatchers.IO) {
            socketDir.mkdirs()
            val videoCaps = videoHost.discoverHardwareCodecs()
            val opened = NativeDisplaySession.open(
                socketDir.absolutePath,
                object : DisplayCallbacks {
                    override fun onReady(ready: Boolean) {
                        updateState {
                            copy(
                                ready = ready,
                                activeWindows = if (ready) activeWindows else 0,
                                pointerLocked = if (ready) pointerLocked else false,
                                imeActive = if (ready) imeActive else false,
                                idleInhibited = if (ready) idleInhibited else false,
                            )
                        }
                    }

                    override fun onActiveWindows(count: Int) {
                        updateState { copy(activeWindows = count.coerceAtLeast(0)) }
                    }

                    override fun onClipboard(mimeType: String, data: ByteArray) {
                        broadcast { it.onClipboardChanged(mimeType, data) }
                    }

                    override fun onPointerLock(locked: Boolean) {
                        updateState { copy(pointerLocked = locked) }
                        broadcast { it.onPointerLockChanged(locked) }
                    }

                    override fun onImeState(
                        active: Boolean,
                        cursorX: Int,
                        cursorY: Int,
                        width: Int,
                        height: Int,
                    ) {
                        updateState { copy(imeActive = active) }
                        broadcast { it.onImeStateChanged(active, cursorX, cursorY, width, height) }
                    }

                    override fun onIdleInhibit(inhibited: Boolean) {
                        updateState { copy(idleInhibited = inhibited) }
                        broadcast { it.onIdleInhibitChanged(inhibited) }
                    }
                },
                videoCaps,
                videoHost,
            )
            videoHost.attachSession(opened)
            nativeSession = opened
            val info = opened.gpuInfo()
            updateState {
                copy(
                    gpuVendor = info.vendor,
                    gpuRenderer = info.renderer,
                    gpuVersion = info.version,
                    vulkanSupported = info.vulkanSupported,
                    vulkanDevice = info.vulkanDevice,
                    vulkanVersion = info.vulkanVersion,
                    zinkCapable = info.zinkCapable,
                    videoDecodeSupported = info.videoDecodeSupported,
                )
            }
        }
    }

    override suspend fun close() {
        withContext(Dispatchers.IO) {
            val current = synchronized(surfaceLock) {
                val existing = nativeSession
                nativeSession = null
                existing
            }
            if (current != null) {
                current.shutdown()
                current.close()
            }
            listeners.kill()
        }
    }

    private fun updateState(transform: DisplayState.() -> DisplayState) {
        val next = stateRef.updateAndGet(transform)
        broadcast { it.onStateChanged(next) }
    }

    private fun broadcast(deliver: (IDisplayListener) -> Unit) {
        val count = listeners.beginBroadcast()
        try {
            for (i in 0 until count) {
                try {
                    deliver(listeners.getBroadcastItem(i))
                } catch (_: RemoteException) {
                }
            }
        } finally {
            listeners.finishBroadcast()
        }
    }

    companion object {
        internal const val TAG = "RosettaDisplay"
        val KEY = RoleKey("display")

        private val fromSurface by lazy {
            NativeLibrary
                .getInstance("android", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
                .getFunction("ANativeWindow_fromSurface")
        }

        internal fun nativeWindowFromSurface(surface: Surface): ULong {
            val pointer = fromSurface.invokePointer(arrayOf(JNIEnv.CURRENT, surface))
            val handle = Pointer.nativeValue(pointer)
            check(handle != 0L) { "ANativeWindow_fromSurface returned null for $surface" }
            return handle.toULong()
        }
    }
}
