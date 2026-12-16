package com.github.rosetta.sys.display

import android.hardware.display.DisplayManager
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.util.Log
import android.view.Display
import android.view.Surface
import com.github.rosetta.binder.BinderCallbackRegistry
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
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import java.util.zip.ZipFile
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Per-container host display worker running hardware EGL/Vulkan probing, embedded Kumquat GPU
 * hosting, virtual DRM/KMS server (`<dir>/kms`), evdev input hub (`<dir>/input`), guest agent
 * bridge (`<dir>/s/agent`), Tokio async hardware video decoding, and AChoreographer VSYNC
 * presentation inside an isolated Worker process.
 */
class DisplayRole(arguments: StringArgument, environment: WorkerEnvironment) :
    Role<StringArgument, DisplayControl>(arguments, environment) {

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<StringArgument, DisplayControl> {
        override val key = KEY
        override val argumentsType = StringArgument::class.java
        override val argumentsSerializer = StringArgument.serializer()

        override fun create(arguments: StringArgument, environment: WorkerEnvironment) =
            DisplayRole(arguments, environment)

        override fun asClient(binder: IBinder): DisplayControl =
            DisplayControlBinder.asClient(binder)

        override fun asBinder(endpoint: DisplayControl, scope: CoroutineScope): IBinder =
            DisplayControlBinder.asBinder(endpoint, scope)
    }

    @Serializable
    internal data class LaunchConfig(val containerId: String, val vulkanDriverPath: String? = null)

    private val launchConfig: LaunchConfig = parseLaunchConfig(arguments.value)
    private val containerId: String = launchConfig.containerId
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

    private val videoHost = VideoDecoderHost()
    private var surfaceGeneration: Long = -1L

    // Keeps the container's display worker alive across Supervisor restarts while SentryRole owns it.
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
                    if (generation < surfaceGeneration) {
                        Log.i(
                            TAG,
                            "Ignoring stale attachSurface(gen=$generation < $surfaceGeneration)",
                        )
                        return@withLock
                    }
                    updateState { copy(firstFramePresented = false) }
                    currentCoroutineContext().ensureActive()
                    val nativeWindow = nativeWindowFromSurface(surface)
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
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (error: IllegalStateException) {
                        // UniFFI throws IllegalStateException before crossing FFI if the handle
                        // was already destroyed; once FFI is entered Rust owns ANativeWindow*.
                        releaseNativeWindow(nativeWindow)
                        throw error
                    }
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

        override suspend fun detachSurface(generation: Long) {
            surfaceMutex.withLock {
                if (generation != surfaceGeneration) {
                    Log.i(
                        TAG,
                        "Ignoring stale detachSurface(gen=$generation != $surfaceGeneration)",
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
        val videoCaps = videoHost.discoverHardwareCodecs()
        val vulkanDriver = launchConfig.vulkanDriverPath?.let { driverPath ->
            NativeVulkanDriver(
                driverPath = driverPath,
                hookLibDir = resolveVulkanHookLibDir(),
            )
        }
        val initialConfig = resolveInitialDisplayConfig()
        val opened = NativeDisplaySession.open(
            socketDir.absolutePath,
            initialConfig,
            videoCaps,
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
                    videoDecodeSupported = info.videoDecodeSupported,
                )
            }
            sessionScope.launch { collectDisplayEvents(opened) }
            if (info.videoDecodeSupported) {
                sessionScope.launch { videoHost.run(opened) }
            }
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
        // Shutdown native servers while collector coroutines are still active so VideoServer can
        // cleanly await MediaCodec Destroy commands before closing streams.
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
                    imeContentPurpose = event.contentPurpose,
                )
            }

            is NativeDisplayEvent.IdleInhibit ->
                updateState { copy(idleInhibited = event.inhibited) }

            is NativeDisplayEvent.ManualImeToggle -> broadcast {
                it.onManualImeToggle(event.show)
            }
        }
    }

    private fun resolveInitialDisplayConfig(): NativeDisplayConfig {
        val dm = applicationContext.resources.displayMetrics
        val display = applicationContext.getSystemService(DisplayManager::class.java)
            ?.getDisplay(Display.DEFAULT_DISPLAY)
        val mode = display?.mode
        val width = (mode?.physicalWidth ?: dm.widthPixels).coerceAtLeast(1)
        val height = (mode?.physicalHeight ?: dm.heightPixels).coerceAtLeast(1)
        val refreshMhz = ((mode?.refreshRate ?: 60f) * 1000f).roundToInt().coerceIn(30_000, 240_000)
        val fallbackDpi = dm.densityDpi.toFloat().coerceAtLeast(120f)
        val xdpi = if (dm.xdpi >= 30f && dm.xdpi.isFinite()) dm.xdpi else fallbackDpi
        val ydpi = if (dm.ydpi >= 30f && dm.ydpi.isFinite()) dm.ydpi else fallbackDpi
        val physWidthMm = (width / xdpi * 25.4f).roundToInt().coerceAtLeast(1)
        val physHeightMm = (height / ydpi * 25.4f).roundToInt().coerceAtLeast(1)
        val scale = when {
            dm.density >= 2.25f -> 2.0f
            dm.density >= 1.5f -> 1.5f
            else -> 1.0f
        }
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
        internal const val TAG = "RosettaDisplay"
        private const val HOOK_LIB_ABI = "arm64-v8a"
        private const val HOOK_LIB_NAME = "libmain_hook.so"
        val KEY = RoleKey("display")

        internal fun parseLaunchConfig(raw: String): LaunchConfig {
            val config = Json.decodeFromString<LaunchConfig>(raw)
            require(config.containerId.isNotEmpty()) {
                "DisplayRole launch argument requires non-empty containerId"
            }
            config.vulkanDriverPath?.let { path ->
                require(
                    path.isNotEmpty() &&
                        path.indexOf('\u0000') < 0 &&
                        path.startsWith('/') &&
                        !path.endsWith('/') &&
                        path.split('/').none { it == ".." } &&
                        path.substringAfterLast('/') != ".",
                ) {
                    "Invalid DisplayRole vulkanDriverPath: '$path'"
                }
            }
            return config
        }

        private val androidLibrary by lazy {
            NativeLibrary.getInstance("android", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
        }

        private val fromSurface by lazy {
            androidLibrary.getFunction("ANativeWindow_fromSurface")
        }

        private val releaseWindow by lazy {
            androidLibrary.getFunction("ANativeWindow_release")
        }

        internal fun nativeWindowFromSurface(surface: Surface): ULong {
            val pointer = fromSurface.invokePointer(arrayOf(JNIEnv.CURRENT, surface))
            val handle = Pointer.nativeValue(pointer)
            check(handle != 0L) { "ANativeWindow_fromSurface returned null for $surface" }
            return handle.toULong()
        }

        private fun releaseNativeWindow(handle: ULong) {
            if (handle != 0UL) {
                releaseWindow.invokeVoid(arrayOf(Pointer(handle.toLong())))
            }
        }
    }
}
