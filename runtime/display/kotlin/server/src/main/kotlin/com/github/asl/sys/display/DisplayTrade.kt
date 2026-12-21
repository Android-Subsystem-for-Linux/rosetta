package com.github.asl.sys.display

import android.hardware.display.DisplayManager
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.util.Log
import android.view.Display
import android.view.Surface
import com.github.asl.binder.BinderCallbackRegistry
import com.github.asl.foundation.sys.LibAndroid
import com.github.asl.parcel.display.DisplayArguments
import com.github.asl.parcel.display.DisplayState
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.google.auto.service.AutoService
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import java.util.zip.ZipFile
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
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
 * Per-container host display employee running hardware EGL/Vulkan probing, embedded Kumquat GPU
 * hosting, virtual DRM/KMS server (`<dir>/kms`), evdev input hub (`<dir>/input`), guest agent
 * bridge (`<dir>/s/agent`), and AChoreographer VSYNC presentation inside an isolated Employee
 * process.
 */
class DisplayTrade(arguments: DisplayArguments, environment: EmployeeEnvironment) :
    Trade<DisplayArguments, DisplayControl>(arguments, environment) {

    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<DisplayArguments, DisplayControl> {
        override val key = KEY
        override val argumentsType = DisplayArguments::class.java
        override val argumentsSerializer = DisplayArguments.serializer()

        override fun create(arguments: DisplayArguments, environment: EmployeeEnvironment) =
            DisplayTrade(arguments, environment)

        override fun asClient(binder: IBinder): DisplayControl =
            DisplayControlBinder.asClient(binder)

        override fun asBinder(endpoint: DisplayControl, scope: CoroutineScope): IBinder =
            DisplayControlBinder.asBinder(endpoint, scope)
    }

    private val containerId: String = arguments.containerId
    private val socketDir: File by lazy {
        DisplaySockets.socketDirectory(applicationContext, containerId)
    }
    private val listeners = BinderCallbackRegistry<DisplaySessionListener>()
    private val surfaceMutex = Mutex()
    private val stateRef = AtomicReference(DisplayState())
    private val closing = AtomicBoolean(false)
    private val sessionScope = CoroutineScope(
        scope.coroutineContext + SupervisorJob(scope.coroutineContext.job),
    )

    @Volatile
    private var nativeSession: NativeDisplaySession? = null

    private val surfaceTracker = SurfaceGenerationTracker()

    internal class SurfaceGenerationTracker {
        private var attachedGeneration: Long = -1L
        private var detachedWatermark: Long = -1L

        fun canAttach(generation: Long): Boolean =
            generation > detachedWatermark && generation >= attachedGeneration

        fun markAttached(generation: Long) {
            attachedGeneration = generation
        }

        fun recordDetach(generation: Long): Boolean {
            if (generation > detachedWatermark) {
                detachedWatermark = generation
            }
            if (attachedGeneration != -1L && generation >= attachedGeneration) {
                attachedGeneration = -1L
                return true
            }
            return false
        }

        fun attachedGeneration(): Long = attachedGeneration

        fun detachedWatermark(): Long = detachedWatermark
    }

    // Keeps the container's display employee alive across Boss restarts while SentryTrade owns it.
    override val retainSelf: Boolean = true

    override val endpoint: DisplayControl = object : DisplayControl {
        override fun socketDirectory(): String {
            check(activeSession() != null) { "Display session unavailable for $containerId" }
            return socketDir.absolutePath
        }

        override fun state(): DisplayState = stateRef.get()

        override fun openInputChannel(): ParcelFileDescriptor {
            val session = checkNotNull(activeSession()) {
                "Display session unavailable for $containerId"
            }
            return ParcelFileDescriptor.adoptFd(session.openInputChannel())
        }

        override suspend fun attachSurface(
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
                surfaceMutex.withLock {
                    val session = checkNotNull(activeSession()) {
                        "Display session unavailable for $containerId"
                    }
                    if (!surfaceTracker.canAttach(generation)) {
                        Log.i(
                            TAG,
                            "Ignoring stale attachSurface(gen=$generation, attached=" +
                                "${surfaceTracker.attachedGeneration()}, detachedWatermark=" +
                                "${surfaceTracker.detachedWatermark()})",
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
                                width,
                                height,
                                refreshMhz,
                                scale,
                                physWidthMm,
                                physHeightMm,
                            )
                        } catch (error: IllegalStateException) {
                            // UniFFI throws IllegalStateException before crossing FFI if the handle
                            // was already destroyed; once FFI is entered Rust owns ANativeWindow*.
                            LibAndroid.nativeWindowRelease(nativeWindow)
                            throw error
                        }
                    }
                    if (!currentCoroutineContext().isActive) {
                        withContext(NonCancellable) {
                            activeSession()?.detachWindow()
                        }
                        throw CancellationException("attachSurface cancelled during native attach")
                    }
                    surfaceTracker.markAttached(generation)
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

        override suspend fun detachSurface(generation: Long) {
            surfaceMutex.withLock {
                if (!surfaceTracker.recordDetach(generation)) {
                    Log.i(
                        TAG,
                        "Recording detachSurface tombstone without detach(gen=$generation, " +
                            "attached=${surfaceTracker.attachedGeneration()}, " +
                            "detachedWatermark=${surfaceTracker.detachedWatermark()})",
                    )
                    return@withLock
                }
                activeSession()?.detachWindow()
                updateState { copy(surfaceAttached = false, firstFramePresented = false) }
            }
        }

        override fun updateScale(scale: Float) {
            val session = activeSession() ?: return
            session.updateScale(scale)
        }

        override fun updateDisplayMetrics(refreshMhz: Int, physWidthMm: Int, physHeightMm: Int) {
            val session = activeSession() ?: return
            session.updateDisplayMetrics(refreshMhz, physWidthMm, physHeightMm)
            if (refreshMhz >= 1_000) {
                updateState { copy(refreshMhz = refreshMhz) }
            }
        }

        override fun updateSafeInsets(topPx: Int, bottomPx: Int, leftPx: Int, rightPx: Int) {
            val session = activeSession() ?: return
            session.updateSafeInsets(topPx, bottomPx, leftPx, rightPx)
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

        override fun registerListener(listener: DisplaySessionListener) {
            listeners.register(listener)
            try {
                listener.onStateChanged(stateRef.get())
            } catch (_: RemoteException) {
            }
        }

        override fun unregisterListener(listener: DisplaySessionListener) {
            listeners.unregister(listener)
        }
    }

    override suspend fun bound() {
        socketDir.mkdirs()
        val vulkanDriver = arguments.vulkanDriverPath?.let { driverPath ->
            NativeVulkanDriver(
                driverPath = driverPath,
                hookLibDir = resolveVulkanHookLibDir(),
            )
        }
        val initialConfig = resolveInitialDisplayConfig()
        val opened = NativeDisplaySession.open(
            socketDir.absolutePath,
            initialConfig,
            vulkanDriver,
        )
        try {
            currentCoroutineContext().ensureActive()
            check(!closing.get()) { "Display session closing for $containerId" }
            nativeSession = opened
            val cutout = applicationContext
                .getSystemService(DisplayManager::class.java)
                ?.getDisplay(Display.DEFAULT_DISPLAY)
                ?.cutout
            opened.updateSafeInsets(
                cutout?.safeInsetTop ?: 0,
                cutout?.safeInsetBottom ?: 0,
                cutout?.safeInsetLeft ?: 0,
                cutout?.safeInsetRight ?: 0,
            )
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
                )
            }
            sessionScope.launch { collectDisplayEvents(opened) }
        } catch (error: Throwable) {
            withContext(NonCancellable) {
                nativeSession = null
                opened.shutdown()
                opened.close()
            }
            throw error
        }
    }

    override suspend fun close() = withContext(NonCancellable) {
        closing.set(true)
        val current = surfaceMutex.withLock {
            nativeSession.also { nativeSession = null }
        }
        // Shutdown native servers while collector coroutines are still active so pending display
        // events drain cleanly before closing handles.
        current?.shutdown()
        sessionScope.coroutineContext.job.cancelAndJoin()
        current?.close()
        listeners.clear()
    }

    private suspend fun collectDisplayEvents(session: NativeDisplaySession) {
        while (true) {
            val event = session.nextDisplayEvent() ?: break
            handleDisplayEvent(event)
        }
    }

    private fun handleDisplayEvent(event: NativeDisplayEvent) {
        when (event) {
            is NativeDisplayEvent.Ready -> updateState {
                copy(
                    ready = event.ready,
                    kmsActive = if (event.ready) kmsActive else false,
                    firstFramePresented = if (event.ready) firstFramePresented else false,
                    imeActive = if (event.ready) imeActive else false,
                    imeHasCursorRect = if (event.ready) imeHasCursorRect else false,
                    imeCursorX = if (event.ready) imeCursorX else 0f,
                    imeCursorY = if (event.ready) imeCursorY else 0f,
                    imeCursorWidth = if (event.ready) imeCursorWidth else 0f,
                    imeCursorHeight = if (event.ready) imeCursorHeight else 0f,
                    imeInsetsReserved = if (event.ready) imeInsetsReserved else false,
                    imeContentPurpose = if (event.ready) imeContentPurpose else 0,
                    idleInhibited = if (event.ready) idleInhibited else false,
                )
            }

            is NativeDisplayEvent.KmsActive -> updateState {
                copy(kmsActive = event.active)
            }

            is NativeDisplayEvent.SurfacePresented -> updateState {
                copy(firstFramePresented = event.presented)
            }

            is NativeDisplayEvent.Clipboard -> broadcast {
                it.onClipboardChanged(event.mimeType, event.data)
            }

            is NativeDisplayEvent.ImeState -> updateState {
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

            is NativeDisplayEvent.IdleInhibit ->
                updateState { copy(idleInhibited = event.inhibited) }

            is NativeDisplayEvent.ManualImeToggle -> broadcast {
                it.onManualImeToggle(event.show)
            }

            is NativeDisplayEvent.ImeInsetsReserved ->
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
        val appInfo = applicationContext.applicationInfo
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

    private fun activeSession(): NativeDisplaySession? = if (closing.get()) null else nativeSession

    private fun updateState(transform: DisplayState.() -> DisplayState) {
        val next = stateRef.updateAndGet(transform)
        broadcast { it.onStateChanged(next) }
    }

    private fun broadcast(deliver: (DisplaySessionListener) -> Unit) {
        listeners.broadcast(deliver)
    }

    companion object {
        internal const val TAG = "AslDisplay"
        private const val HOOK_LIB_ABI = "arm64-v8a"
        private const val HOOK_LIB_NAME = "libmain_hook.so"
        val KEY = TradeKey("display")
    }
}
