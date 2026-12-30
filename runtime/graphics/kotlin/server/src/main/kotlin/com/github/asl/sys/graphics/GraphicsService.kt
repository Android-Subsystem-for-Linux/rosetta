package com.github.asl.sys.graphics

import android.hardware.display.DisplayManager
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import android.view.Display
import android.view.Surface
import com.github.asl.binder.BinderCallbackRegistry
import com.github.asl.foundation.os.LibAndroid
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.parcel.graphics.DisplayState
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeService
import com.github.asl.sys.graphics.bindings.NativeDisplayConfig
import com.github.asl.sys.graphics.bindings.NativeGraphicsEvent
import com.github.asl.sys.graphics.bindings.NativeGraphicsSession
import com.github.asl.sys.graphics.bindings.NativeVulkanDriver
import com.google.auto.service.AutoService
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import java.util.zip.ZipFile
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Per-container host graphics employee running hardware EGL/Vulkan probing, embedded Kumquat GPU
 * hosting, virtual DRM/KMS server (`<dir>/kms`), evdev input hub (`<dir>/input`), guest agent
 * bridge (`<dir>/s/agent`), and AChoreographer VSYNC presentation inside an isolated Employee
 * process.
 */
class GraphicsService : EmployeeService<GraphicsArguments>() {
    @AutoService(EmployeeFactory::class)
    class Factory :
        EmployeeFactory<GraphicsArguments>(
            type = TYPE,
            argumentsType = GraphicsArguments::class.java,
            argumentsSerializer = GraphicsArguments.serializer(),
            serviceFactory = ::GraphicsService,
        )

    private val containerId: String get() = arguments.containerId
    private val socketDir: File by lazy {
        GraphicsSockets.socketDirectory(applicationContext, containerId)
    }
    private val listeners = BinderCallbackRegistry<GraphicsSessionListener>()
    private val surfaceMutex = Mutex()
    private val stateRef = AtomicReference(DisplayState())
    private val closing = AtomicBoolean(false)
    private val sessionScope by lazy {
        CoroutineScope(scope.coroutineContext + SupervisorJob(scope.coroutineContext.job))
    }

    @Volatile
    private var nativeSession: NativeGraphicsSession? = null

    private var surfaceGeneration: Long = -1L
    private var detachedWatermark: Long = -1L

    // Keeps the container's graphics employee alive across Supervisor restarts while SentryService
    // owns it.
    override val retainSelf: Boolean = true

    override fun createEndpointBinder(): IBinder = GraphicsControlBinder.asBinder(
        object : GraphicsControl {
            override fun socketDirectory(): String {
                check(activeSession() != null) { "Graphics session unavailable for $containerId" }
                return socketDir.absolutePath
            }

            override fun state(): DisplayState = stateRef.get()

            override fun openInputChannel(): ParcelFileDescriptor {
                val session = checkNotNull(activeSession()) {
                    "Graphics session unavailable for $containerId"
                }
                return ParcelFileDescriptor.adoptFd(session.openInputChannel())
            }

            override suspend fun attachSurface(
                surface: Surface,
                surfaceWidth: Int,
                surfaceHeight: Int,
                kmsWidth: Int,
                kmsHeight: Int,
                refreshMhz: Int,
                scale: Float,
                physWidthMm: Int,
                physHeightMm: Int,
                isExternal: Boolean,
                generation: Long,
            ) {
                try {
                    surfaceMutex.withLock {
                        val session = checkNotNull(activeSession()) {
                            "Graphics session unavailable for $containerId"
                        }
                        if (generation <= detachedWatermark || generation < surfaceGeneration) {
                            Log.i(
                                TAG,
                                "Ignoring stale attachSurface(gen=$generation, " +
                                    "attached=$surfaceGeneration, " +
                                    "detachedWatermark=$detachedWatermark)",
                            )
                            return@withLock
                        }
                        updateState { copy(firstFramePresented = false) }
                        currentCoroutineContext().ensureActive()
                        withContext(NonCancellable) {
                            val nativeWindow = LibAndroid.nativeWindowFromSurface(surface)
                            try {
                                session.attachWindow(
                                    nativeWindow,
                                    surfaceWidth,
                                    surfaceHeight,
                                    kmsWidth,
                                    kmsHeight,
                                    refreshMhz,
                                    scale,
                                    physWidthMm,
                                    physHeightMm,
                                    isExternal,
                                )
                            } catch (error: IllegalStateException) {
                                // UniFFI throws IllegalStateException before crossing FFI if the
                                // handle was already destroyed; once FFI is entered Rust owns
                                // ANativeWindow*.
                                LibAndroid.nativeWindowRelease(nativeWindow)
                                throw error
                            }
                        }
                        if (!currentCoroutineContext().isActive) {
                            withContext(NonCancellable) {
                                activeSession()?.detachWindow()
                            }
                            throw CancellationException(
                                "attachSurface cancelled during native attach",
                            )
                        }
                        surfaceGeneration = generation
                        updateState {
                            copy(
                                surfaceAttached = true,
                                width = kmsWidth,
                                height = kmsHeight,
                                refreshMhz = refreshMhz.coerceAtLeast(1_000),
                            )
                        }
                    }
                } finally {
                    surface.release()
                }
            }

            override suspend fun configureDisplay(
                kmsWidth: Int,
                kmsHeight: Int,
                refreshMhz: Int,
                scale: Float,
                physWidthMm: Int,
                physHeightMm: Int,
            ) {
                surfaceMutex.withLock {
                    val session = checkNotNull(activeSession()) {
                        "Graphics session unavailable for $containerId"
                    }
                    session.configureDisplay(
                        kmsWidth,
                        kmsHeight,
                        refreshMhz,
                        scale,
                        physWidthMm,
                        physHeightMm,
                    )
                    updateState {
                        copy(
                            width = kmsWidth,
                            height = kmsHeight,
                            refreshMhz = refreshMhz.coerceAtLeast(1_000),
                        )
                    }
                }
            }

            override suspend fun detachSurface(generation: Long) {
                surfaceMutex.withLock {
                    if (generation > detachedWatermark) {
                        detachedWatermark = generation
                    }
                    if (surfaceGeneration == -1L || generation < surfaceGeneration) {
                        Log.i(
                            TAG,
                            "Recording detachSurface tombstone without detach(gen=$generation, " +
                                "attached=$surfaceGeneration, " +
                                "detachedWatermark=$detachedWatermark)",
                        )
                        return@withLock
                    }
                    surfaceGeneration = -1L
                    activeSession()?.detachWindow()
                    updateState { copy(surfaceAttached = false, firstFramePresented = false) }
                }
            }

            override fun updateScale(scale: Float) {
                val session = activeSession() ?: return
                session.updateScale(scale)
            }

            override fun updateDisplayMetrics(
                refreshMhz: Int,
                physWidthMm: Int,
                physHeightMm: Int,
            ) {
                val session = activeSession() ?: return
                session.updateDisplayMetrics(refreshMhz, physWidthMm, physHeightMm)
                if (refreshMhz >= 1_000) {
                    updateState { copy(refreshMhz = refreshMhz) }
                }
            }

            override fun updateSafeArea(topPx: Int, bottomPx: Int, leftPx: Int, rightPx: Int) {
                val session = activeSession() ?: return
                session.updateSafeArea(topPx, bottomPx, leftPx, rightPx)
            }

            override fun setViewport(zoom: Float, panX: Float, panY: Float) {
                val session = activeSession() ?: return
                session.setViewport(zoom, panX, panY)
            }

            override fun setImeOcclusion(bottomFraction: Float) {
                val session = activeSession() ?: return
                session.setImeOcclusion(bottomFraction)
            }

            override suspend fun setClipboard(mimeType: String, data: ByteArray) {
                val session = activeSession() ?: return
                session.setClipboard(mimeType, data)
            }

            override fun registerListener(listener: GraphicsSessionListener) {
                listeners.register(listener)
            }

            override fun unregisterListener(listener: GraphicsSessionListener) {
                listeners.unregister(listener)
            }
        },
        scope,
    )

    override suspend fun onStartEmployee() {
        socketDir.mkdirs()
        val driverPath = withContext(Dispatchers.IO) {
            VulkanDriverStore.default(applicationContext)
                .resolveForLaunch(arguments.vulkanDriverSpec)
        }
        val vulkanDriver = driverPath?.let { path ->
            NativeVulkanDriver(
                driverPath = path,
                hookLibDir = resolveVulkanHookLibDir(),
            )
        }
        val initialConfig = resolveInitialDisplayConfig()
        val opened = NativeGraphicsSession.open(
            socketDir.absolutePath,
            initialConfig,
            vulkanDriver,
        )
        try {
            currentCoroutineContext().ensureActive()
            check(!closing.get()) { "Graphics session closing for $containerId" }
            nativeSession = opened
            val info = opened.gpuInfo()
            try {
                withContext(Dispatchers.IO) {
                    VulkanDriverStore.default(applicationContext)
                        .recordGpuProbe(info.vendor, info.renderer)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Exception) {
                Log.w(TAG, "Failed to cache GPU probe identity", err)
            }
            updateState {
                copy(
                    gpuVendor = info.vendor,
                    gpuRenderer = info.renderer,
                    gpuVersion = info.version,
                    vulkanSupported = info.vulkanSupported,
                    vulkanDevice = info.vulkanDevice,
                    vulkanVersion = info.vulkanVersion,
                    zinkCapable = info.zinkCapable,
                )
            }
            sessionScope.launch { collectGraphicsEvents(opened) }
        } catch (error: Throwable) {
            withContext(NonCancellable) {
                nativeSession = null
                opened.shutdown()
                opened.close()
            }
            throw error
        }
    }

    override suspend fun onClose() = withContext(NonCancellable) {
        closing.set(true)
        val current = surfaceMutex.withLock {
            nativeSession.also { nativeSession = null }
        }
        // Shutdown native servers while collector coroutines are still active so pending graphics
        // events drain cleanly before closing handles.
        current?.shutdown()
        sessionScope.coroutineContext.job.cancelAndJoin()
        current?.close()
        listeners.clear()
    }

    private suspend fun collectGraphicsEvents(session: NativeGraphicsSession) {
        while (true) {
            val event = session.nextGraphicsEvent() ?: break
            handleGraphicsEvent(event)
        }
    }

    private fun handleGraphicsEvent(event: NativeGraphicsEvent) {
        when (event) {
            is NativeGraphicsEvent.Ready -> updateState {
                copy(
                    ready = event.ready,
                    kmsActive = event.ready && kmsActive,
                    firstFramePresented = event.ready && firstFramePresented,
                    imeActive = event.ready && imeActive,
                    imeHasCursorRect = event.ready && imeHasCursorRect,
                    imeCursorX = if (event.ready) imeCursorX else 0f,
                    imeCursorY = if (event.ready) imeCursorY else 0f,
                    imeCursorWidth = if (event.ready) imeCursorWidth else 0f,
                    imeCursorHeight = if (event.ready) imeCursorHeight else 0f,
                    imeInsetsReserved = event.ready && imeInsetsReserved,
                    imeContentPurpose = if (event.ready) imeContentPurpose else 0,
                    idleInhibited = event.ready && idleInhibited,
                )
            }

            is NativeGraphicsEvent.KmsActive -> updateState {
                copy(kmsActive = event.active)
            }

            is NativeGraphicsEvent.SurfacePresented -> updateState {
                copy(firstFramePresented = event.presented)
            }

            is NativeGraphicsEvent.Clipboard -> {
                if (shouldBroadcastClipboard(event.mimeType, event.data)) {
                    broadcast { it.onClipboardChanged(event.mimeType, event.data) }
                } else {
                    Log.w(
                        TAG,
                        "Dropping guest clipboard event (mime=${event.mimeType}, " +
                            "bytes=${event.data.size}, max=$MAX_CLIPBOARD_BYTES)",
                    )
                }
            }

            is NativeGraphicsEvent.ImeState -> updateState {
                copy(
                    imeActive = event.active,
                    imeHasCursorRect = event.active && event.hasCursorRect,
                    imeCursorX = if (event.active && event.hasCursorRect) event.cursorX else 0f,
                    imeCursorY = if (event.active && event.hasCursorRect) event.cursorY else 0f,
                    imeCursorWidth = if (event.active && event.hasCursorRect) event.width else 0f,
                    imeCursorHeight = if (event.active && event.hasCursorRect) event.height else 0f,
                    imeContentPurpose = event.contentPurpose,
                )
            }

            is NativeGraphicsEvent.IdleInhibit ->
                updateState { copy(idleInhibited = event.inhibited) }

            is NativeGraphicsEvent.ManualImeToggle -> broadcast {
                it.onManualImeToggle(event.show)
            }

            is NativeGraphicsEvent.ImeInsetsReserved ->
                updateState { copy(imeInsetsReserved = event.reserved) }
        }
    }

    private fun resolveInitialDisplayConfig(): NativeDisplayConfig {
        val dm = applicationContext.resources.displayMetrics
        val display = applicationContext.getSystemService(DisplayManager::class.java)
            ?.getDisplay(Display.DEFAULT_DISPLAY)
        val mode = display?.mode
        val width = (mode?.physicalWidth ?: dm.widthPixels).coerceAtLeast(1)
        val height = (mode?.physicalHeight ?: dm.heightPixels).coerceAtLeast(1)
        val refreshMhz = DisplayMetrics.refreshRateMilliHz(mode?.refreshRate ?: 60f)
        val (physWidthMm, physHeightMm) = DisplayMetrics.physicalSizeMm(width, height, dm)
        val scale = DisplayMetrics.defaultHiDpiScale(dm.density)
        return NativeDisplayConfig(
            width = width,
            height = height,
            refreshMhz = refreshMhz,
            scale = scale,
            physWidthMm = physWidthMm,
            physHeightMm = physHeightMm,
        )
    }

    private fun resolveVulkanHookLibDir(): String {
        val appInfo = ProcessContext.liveApplicationInfo(applicationContext)
            ?: applicationContext.applicationInfo
        val nativeDir = appInfo.nativeLibraryDir
        if (!nativeDir.isNullOrEmpty() && File(nativeDir, HOOK_LIB_NAME).isFile) {
            return nativeDir
        }
        val entryPath = "lib/$HOOK_LIB_ABI/$HOOK_LIB_NAME"
        val apkPaths = buildList {
            appInfo.sourceDir?.let(::add)
            appInfo.splitSourceDirs?.forEach(::add)
        }
        for (apkPath in apkPaths) {
            val hasHook = try {
                ZipFile(apkPath).use { it.getEntry(entryPath) != null }
            } catch (e: IOException) {
                Log.w(TAG, "Failed to inspect APK $apkPath for $entryPath", e)
                false
            }
            if (hasHook) {
                return "$apkPath!/lib/$HOOK_LIB_ABI"
            }
        }
        error("Unable to locate $HOOK_LIB_NAME in nativeLibraryDir or installed APKs")
    }

    private fun activeSession(): NativeGraphicsSession? = if (closing.get()) null else nativeSession

    private fun updateState(transform: DisplayState.() -> DisplayState) {
        val next = stateRef.updateAndGet(transform)
        broadcast { it.onStateChanged(next) }
    }

    private fun broadcast(deliver: (GraphicsSessionListener) -> Unit) {
        listeners.broadcast(deliver)
    }

    companion object {
        internal const val TAG = "AslGraphics"
        internal const val MAX_CLIPBOARD_BYTES = 128 * 1024
        private const val HOOK_LIB_ABI = "arm64-v8a"
        private const val HOOK_LIB_NAME = "libmain_hook.so"
        val TYPE = EmployeeType("graphics")

        internal fun shouldBroadcastClipboard(mimeType: String, data: ByteArray): Boolean =
            mimeType.startsWith("text/") && data.isNotEmpty() && data.size <= MAX_CLIPBOARD_BYTES
    }
}
