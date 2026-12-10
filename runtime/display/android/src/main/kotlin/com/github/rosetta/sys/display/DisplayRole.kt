package com.github.rosetta.sys.display

import android.content.pm.PackageManager
import android.os.Build
import android.os.IBinder
import android.os.RemoteCallbackList
import android.os.RemoteException
import android.util.Log
import android.view.Surface
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelUnit
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.StringArgument
import com.google.auto.service.AutoService
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicReference
import java.util.zip.ZipFile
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
 * Per-container host display worker running hardware EGL/GLES probing, embedded Kumquat GPU
 * hosting, native pure-Rust Wayland server (`<dir>/s/wayland-0`), Tokio async hardware video
 * decoding, and AChoreographer VSYNC presentation inside an isolated Worker process.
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

    @Serializable
    internal data class LaunchConfig(val containerId: String, val vulkanDriverPath: String? = null)

    private val launchConfig: LaunchConfig = parseLaunchConfig(arguments.value)
    private val containerId: String = launchConfig.containerId
    private val socketDir: File by lazy {
        DisplaySockets.socketDirectory(applicationContext, containerId)
    }
    private val listeners = RemoteCallbackList<IDisplayListener>()
    private val surfaceMutex = Mutex()
    private val stateRef = AtomicReference(DisplayState())
    private val sessionScope = CoroutineScope(
        scope.coroutineContext + SupervisorJob(scope.coroutineContext.job),
    )

    @Volatile
    private var nativeSession: NativeDisplaySession? = null

    private val videoHost = VideoDecoderHost()
    private var surfaceGeneration: Long = -1L

    // Keeps the container's display worker alive across Supervisor restarts while SentryRole owns it.
    override val retainSelf: Boolean = true

    override val endpoint: IDisplay = object : IDisplay.Stub() {
        override fun socketDirectory(): String = syncBinder {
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
            reply: AsyncReply<ParcelUnit>,
        ) = asyncUnit(reply, onRejected = { surface.release() }) {
            try {
                surfaceMutex.withLock {
                    val session = checkNotNull(nativeSession) {
                        "Display session unavailable for $containerId"
                    }
                    if (generation < surfaceGeneration) {
                        Log.i(
                            TAG,
                            "Ignoring stale attachSurface(gen=$generation < $surfaceGeneration)",
                        )
                        return@withLock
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

        override fun detachSurface(generation: Long, reply: AsyncReply<ParcelUnit>) =
            asyncUnit(reply) {
                surfaceMutex.withLock {
                    if (generation != surfaceGeneration) {
                        Log.i(
                            TAG,
                            "Ignoring stale detachSurface(gen=$generation != $surfaceGeneration)",
                        )
                        return@withLock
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
        socketDir.mkdirs()
        val videoCaps = videoHost.discoverHardwareCodecs()
        val titlebarFonts = resolveTitlebarFonts()
        val vulkanDriver = launchConfig.vulkanDriverPath?.let { driverPath ->
            NativeVulkanDriver(
                driverPath = driverPath,
                hookLibDir = resolveVulkanHookLibDir(),
            )
        }
        val opened = NativeDisplaySession.open(
            socketDir.absolutePath,
            videoCaps,
            titlebarFonts,
            vulkanDriver,
        )
        try {
            currentCoroutineContext().ensureActive()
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
        val current = surfaceMutex.withLock {
            nativeSession.also { nativeSession = null }
        }
        // Shutdown native servers while collector coroutines are still active so VideoServer can
        // cleanly await MediaCodec Destroy commands before closing streams.
        current?.shutdown()
        sessionScope.coroutineContext.job.cancelAndJoin()
        current?.close()
        listeners.kill()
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
                    activeWindows = if (event.ready) activeWindows else 0,
                    pointerLocked = if (event.ready) pointerLocked else false,
                    imeActive = if (event.ready) imeActive else false,
                    idleInhibited = if (event.ready) idleInhibited else false,
                )
            }

            is NativeDisplayEvent.ActiveWindows -> updateState {
                copy(activeWindows = event.count.coerceAtLeast(0))
            }

            is NativeDisplayEvent.Clipboard -> broadcast {
                it.onClipboardChanged(event.mimeType, event.data)
            }

            is NativeDisplayEvent.PointerLock -> {
                updateState { copy(pointerLocked = event.locked) }
                broadcast { it.onPointerLockChanged(event.locked) }
            }

            is NativeDisplayEvent.ImeState -> {
                updateState { copy(imeActive = event.active) }
                broadcast {
                    it.onImeStateChanged(
                        event.active,
                        event.cursorX,
                        event.cursorY,
                        event.width,
                        event.height,
                    )
                }
            }

            is NativeDisplayEvent.IdleInhibit -> {
                updateState { copy(idleInhibited = event.inhibited) }
                broadcast { it.onIdleInhibitChanged(event.inhibited) }
            }
        }
    }

    private fun resolveTitlebarFonts(): List<NativeFontSlice> {
        val apkPath = applicationContext.applicationInfo.sourceDir ?: return emptyList()
        val meta = runCatching {
            val pm = applicationContext.packageManager
            val pkg = applicationContext.packageName
            val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getApplicationInfo(
                    pkg,
                    PackageManager.ApplicationInfoFlags.of(PackageManager.GET_META_DATA.toLong()),
                )
            } else {
                // Required on API 29-32 before ApplicationInfoFlags existed.
                @Suppress("DEPRECATION")
                pm.getApplicationInfo(pkg, PackageManager.GET_META_DATA)
            }
            info.metaData
        }.getOrNull() ?: return emptyList()

        val result = ArrayList<NativeFontSlice>(2)
        for (key in listOf(META_TITLEBAR_FONT_ASSET, META_TITLEBAR_FALLBACK_FONT_ASSET)) {
            val assetPath = meta.getString(key)?.takeIf { it.isNotBlank() } ?: continue
            try {
                applicationContext.assets.openFd(assetPath).use { afd ->
                    if (afd.length > 0L) {
                        result.add(
                            NativeFontSlice(
                                path = apkPath,
                                offset = afd.startOffset.toULong(),
                                length = afd.length.toULong(),
                            ),
                        )
                    }
                }
            } catch (error: IOException) {
                Log.w(TAG, "Unable to open titlebar font asset '$assetPath'", error)
            }
        }
        return result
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
        private const val HOOK_LIB_ABI = "arm64-v8a"
        private const val HOOK_LIB_NAME = "libmain_hook.so"
        private const val META_TITLEBAR_FONT_ASSET =
            "com.github.rosetta.display.TITLEBAR_FONT_ASSET"
        private const val META_TITLEBAR_FALLBACK_FONT_ASSET =
            "com.github.rosetta.display.TITLEBAR_FALLBACK_FONT_ASSET"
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
