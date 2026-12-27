package com.github.asl.sys.camera

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.os.Build
import android.util.Log
import android.util.Range
import android.util.Size
import android.view.Display
import android.view.OrientationEventListener
import android.view.Surface
import androidx.camera.camera2.Camera2Config
import androidx.camera.camera2.interop.Camera2Interop
import androidx.camera.core.CameraUnavailableException
import androidx.camera.core.CameraXConfig
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.SessionConfig
import androidx.camera.core.UseCase
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ExperimentalCameraProviderConfiguration
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleOwner
import com.github.asl.foundation.os.LibAndroid
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.process.ForegroundLease
import com.github.asl.process.ManagedSessionService
import com.github.asl.sys.camera.bindings.CameraException
import com.github.asl.sys.camera.bindings.CameraHost
import com.github.asl.sys.camera.bindings.NativeCameraSession
import com.github.asl.sys.camera.bindings.NativeCpuFrameMeta
import java.io.File
import java.nio.Buffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Coordinates one native [NativeCameraSession] with lazy CameraX binding, live runtime `CAMERA`
 * permission checks, on-demand `FOREGROUND_SERVICE_TYPE_CAMERA` leasing, and streaming-only
 * [OrientationEventListener] tracking via UniFFI 0.33 async [CameraHost] callbacks.
 */
internal class CameraSessionHost private constructor(
    private val appContext: Context,
    private val lifecycleOwner: LifecycleOwner,
    parentScope: CoroutineScope,
    private val acquireForegroundService: suspend (Int, (() -> Unit)?) -> ForegroundLease?,
    private val notifyIdleStateChanged: () -> Unit,
    private val camerasByIndex: Map<UInt, CameraDeviceDiscovery.DiscoveredCamera>,
    private val idleFlag: AtomicBoolean,
) : CameraHost,
    ManagedSessionService.Session {
    private data class BindingKey(val cameraIndex: UInt, val mode: UInt)

    private class ActiveBinding(
        val camera: CameraDeviceDiscovery.DiscoveredCamera,
        val mode: UInt,
        val useCase: UseCase,
        val requestedFps: UInt,
        val active: AtomicBoolean = AtomicBoolean(true),
    )

    internal data class StreamStopPlan(
        val unbindAll: Boolean,
        val unbindCameraId: String?,
        val rebindCameraId: String?,
    )

    private class ActiveFgsLease(val token: Any, val lease: ForegroundLease)

    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val lifecycleMutex = Mutex()
    private val sessionRef = AtomicReference<NativeCameraSession?>(null)

    @OptIn(ExperimentalCoroutinesApi::class)
    private val analyzerExecutor: Executor = Dispatchers.IO.limitedParallelism(1).asExecutor()
    private val activeBindings = ConcurrentHashMap<BindingKey, ActiveBinding>()
    private val activeSessionConfigs = HashMap<String, SessionConfig>()
    private val lastDeviceOrientation = AtomicInteger(0)
    private val currentSurfaceRotation = AtomicInteger(0)

    private var cameraProvider: ProcessCameraProvider? = null
    private var fgsLease: ActiveFgsLease? = null
    private var orientationListener: OrientationEventListener? = null
    private var closed = false

    override val isIdle: Boolean
        get() = idleFlag.get()

    private fun attachSession(session: NativeCameraSession) {
        sessionRef.set(session)
    }

    override fun onActiveStreamsChanged(activeCount: UInt) {
        idleFlag.set(activeCount == 0u)
        notifyIdleStateChanged()
    }

    override suspend fun startStream(
        cameraIndex: UInt,
        mode: UInt,
        width: UInt,
        height: UInt,
        fps: UInt,
        surfaceWindow: ULong,
    ) {
        lifecycleMutex.withLock {
            handleStartStreamLocked(cameraIndex, mode, width, height, fps, surfaceWindow)
        }
    }

    override suspend fun stopStream(cameraIndex: UInt, mode: UInt) {
        lifecycleMutex.withLock {
            handleStopStreamLocked(cameraIndex, mode)
        }
    }

    private suspend fun handleStartStreamLocked(
        cameraIndex: UInt,
        mode: UInt,
        width: UInt,
        height: UInt,
        fps: UInt,
        surfaceWindow: ULong,
    ) {
        if (closed) {
            throw CameraException.Io("camera host closed")
        }
        val camera = camerasByIndex[cameraIndex]
            ?: throw CameraException.NoDevice("unknown camera $cameraIndex")
        if (!hasCameraPermission()) {
            Log.w(CameraService.TAG, "Camera permission denied for camera $cameraIndex")
            throw CameraException.PermissionDenied("CAMERA permission denied")
        }
        if (!ensureCameraFgsLease()) {
            Log.w(CameraService.TAG, "Camera foreground service lease denied")
            throw CameraException.PermissionDenied("camera foreground service lease denied")
        }

        val key = BindingKey(cameraIndex, mode)
        if (activeBindings.containsKey(key)) {
            return
        }

        try {
            preemptOtherCameraBindingsLocked(camera)
            val useCase = bindCameraUseCase(camera, mode, width, height, fps, surfaceWindow)
            activeBindings[key] = useCase
            if (activeBindings.size == 1) {
                withContext(Dispatchers.Main.immediate) { startOrientationTracking() }
            }
        } catch (cancel: CancellationException) {
            rollbackIfIdle()
            throw cancel
        } catch (error: SecurityException) {
            Log.w(CameraService.TAG, "CameraX security failure on camera $cameraIndex", error)
            rollbackIfIdle()
            throw CameraException.PermissionDenied(error.message ?: "security exception").apply {
                initCause(error)
            }
        } catch (error: CameraUnavailableException) {
            Log.w(CameraService.TAG, "Camera $cameraIndex unavailable", error)
            rollbackIfIdle()
            throw CameraException.Busy(error.message ?: "camera unavailable").apply {
                initCause(error)
            }
        } catch (error: IllegalArgumentException) {
            Log.w(CameraService.TAG, "Camera $cameraIndex bind rejected", error)
            rollbackIfIdle()
            throw CameraException.Busy(error.message ?: "camera bind rejected").apply {
                initCause(error)
            }
        } catch (error: Exception) {
            Log.w(CameraService.TAG, "Camera $cameraIndex start failed", error)
            rollbackIfIdle()
            throw CameraException.Io(error.message ?: "camera start failed").apply {
                initCause(error)
            }
        }
    }

    private suspend fun bindCameraUseCase(
        camera: CameraDeviceDiscovery.DiscoveredCamera,
        mode: UInt,
        width: UInt,
        height: UInt,
        fps: UInt,
        surfaceWindow: ULong,
    ): ActiveBinding {
        val surfaceRot = queryDisplaySurfaceRotation()
        currentSurfaceRotation.set(surfaceRot)
        lastDeviceOrientation.set((360 - surfaceRot) % 360)

        return withContext(Dispatchers.Main.immediate) {
            val provider = getOrInitProvider()
            val selector = Camera2Interop.getCameraSelectorFromCameraId(camera.cameraId)
            val activeFlag = AtomicBoolean(true)
            val useCase = when (mode) {
                MODE_CPU_MEMFD -> buildImageAnalysis(
                    camera = camera,
                    width = width.toInt(),
                    height = height.toInt(),
                )

                MODE_HW_AHB -> {
                    val rotDeg = CameraRotation.computeFrameRotationDegrees(
                        sensorOrientation = camera.info.sensorOrientation.toInt(),
                        facing = camera.info.facing,
                        surfaceRotationDegrees = surfaceRot,
                    )
                    sessionRef.get()?.updateStreamTransform(
                        camera.info.cameraIndex,
                        rotDeg,
                        CameraRotation.shouldMirrorHorizontal(camera.info.facing),
                    )
                    buildPreview(
                        width = width.toInt(),
                        height = height.toInt(),
                        surfaceWindow = surfaceWindow,
                        activeFlag = activeFlag,
                    )
                }

                else -> throw IllegalArgumentException("Unsupported stream mode $mode")
            }
            val siblingBindings = activeBindings.values
                .filter { it.camera.cameraId == camera.cameraId }
            val allUseCases = siblingBindings.map { it.useCase } + useCase
            val targetFps = maxOf(fps, siblingBindings.maxOfOrNull { it.requestedFps } ?: 0u)
            val sessionConfig = buildCameraSessionConfig(
                provider = provider,
                selector = selector,
                camera = camera,
                useCases = allUseCases,
                requestedFps = targetFps,
            )
            provider.bindToLifecycle(lifecycleOwner, selector, sessionConfig)
            activeSessionConfigs[camera.cameraId] = sessionConfig
            ActiveBinding(
                camera = camera,
                mode = mode,
                useCase = useCase,
                requestedFps = fps,
                active = activeFlag,
            )
        }
    }

    private suspend fun preemptOtherCameraBindingsLocked(
        targetCamera: CameraDeviceDiscovery.DiscoveredCamera,
    ) {
        val displacedIds = findDisplacedCameraIds(
            activeCameraIds = activeBindings.values.map { it.camera.cameraId },
            targetCameraId = targetCamera.cameraId,
        )
        if (displacedIds.isEmpty()) return
        val displaced = activeBindings.entries
            .filter { it.value.camera.cameraId in displacedIds }
            .map { entry -> entry.key to entry.value }
        for ((key, _) in displaced) {
            activeBindings.remove(key)
        }
        withContext(NonCancellable + Dispatchers.Main.immediate) {
            val provider = cameraProvider
            for ((_, binding) in displaced) {
                binding.active.set(false)
            }
            // CameraX 1.7.0 silently calls `otherCamera.unbindAll()` on the same LifecycleOwner
            // when binding a different non-legacy SessionConfig camera; unbind explicitly and
            // notify Rust so no zombie ActiveBinding or GL stream remains.
            for (cameraId in displacedIds) {
                activeSessionConfigs.remove(cameraId)?.let { provider?.unbind(it) }
            }
        }
        val session = sessionRef.get()
        for ((_, binding) in displaced) {
            session?.reportStreamError(
                binding.camera.info.cameraIndex,
                binding.mode,
                CameraException.Busy(
                    "camera ${binding.camera.info.cameraIndex} preempted by " +
                        "camera ${targetCamera.info.cameraIndex}",
                ),
            )
        }
    }

    private fun buildCameraSessionConfig(
        provider: ProcessCameraProvider,
        selector: androidx.camera.core.CameraSelector,
        camera: CameraDeviceDiscovery.DiscoveredCamera,
        useCases: List<UseCase>,
        requestedFps: UInt,
    ): SessionConfig {
        // CameraInfo.getSupportedFrameRateRanges(SessionConfig) defaults to emptySet() in
        // CameraX 1.7.0's CameraInfoAdapter; query the 0-arg overload backed by camera metadata.
        val supportedRanges = provider
            .getCameraInfo(selector)
            .getSupportedFrameRateRanges()
            .map { range -> range.lower to range.upper }
        val targetFpsRange = CameraDeviceDiscovery.selectTargetFpsRange(
            requestedFps = requestedFps,
            availableRanges = supportedRanges.ifEmpty { camera.fpsRanges },
        )
        return if (targetFpsRange != null) {
            SessionConfig.Builder(useCases)
                .setFrameRateRange(Range(targetFpsRange.first, targetFpsRange.second))
                .build()
        } else {
            SessionConfig(useCases = useCases)
        }
    }

    private fun buildImageAnalysis(
        camera: CameraDeviceDiscovery.DiscoveredCamera,
        width: Int,
        height: Int,
    ): ImageAnalysis {
        val selector = ResolutionSelector.Builder()
            .setResolutionStrategy(
                ResolutionStrategy(
                    Size(width, height),
                    ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER,
                ),
            )
            .build()
        val analysis = ImageAnalysis.Builder()
            .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .setOutputImageRotationEnabled(false)
            .setResolutionSelector(selector)
            .build()
        analysis.setAnalyzer(analyzerExecutor) { imageProxy ->
            deliverCpuImage(camera, imageProxy)
        }
        return analysis
    }

    private fun deliverCpuImage(
        camera: CameraDeviceDiscovery.DiscoveredCamera,
        imageProxy: ImageProxy,
    ) {
        try {
            val session = sessionRef.get() ?: return
            val planes = imageProxy.planes
            if (planes.size < 3) return
            val yBuf = planes[0].buffer
            val uBuf = planes[1].buffer
            val vBuf = planes[2].buffer
            val yView: Buffer = yBuf
            val uView: Buffer = uBuf
            val vView: Buffer = vBuf
            yView.rewind()
            uView.rewind()
            vView.rewind()
            val rotDeg = CameraRotation.computeFrameRotationDegrees(
                sensorOrientation = camera.info.sensorOrientation.toInt(),
                facing = camera.info.facing,
                surfaceRotationDegrees = currentSurfaceRotation.get(),
            )
            val meta = NativeCpuFrameMeta(
                cameraIndex = camera.info.cameraIndex,
                strideY = planes[0].rowStride.toUInt(),
                strideU = planes[1].rowStride.toUInt(),
                strideV = planes[2].rowStride.toUInt(),
                uvPixelStride = planes[1].pixelStride.toUInt(),
                srcWidth = imageProxy.width.toUInt(),
                srcHeight = imageProxy.height.toUInt(),
                rotationDeg = rotDeg,
                mirrorH = CameraRotation.shouldMirrorHorizontal(camera.info.facing),
                timestampNs = imageProxy.imageInfo.timestamp,
            )
            session.onCpuFrame(meta, yBuf, uBuf, vBuf)
        } catch (error: Exception) {
            Log.w(CameraService.TAG, "CPU camera frame delivery failed", error)
        } finally {
            imageProxy.close()
        }
    }

    private fun buildPreview(
        width: Int,
        height: Int,
        surfaceWindow: ULong,
        activeFlag: AtomicBoolean,
    ): Preview {
        val selector = ResolutionSelector.Builder()
            .setResolutionStrategy(
                ResolutionStrategy(
                    Size(width, height),
                    ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER,
                ),
            )
            .build()
        val preview = Preview.Builder()
            .setResolutionSelector(selector)
            .build()
        // Run SurfaceProvider on Main so nativeWindowToSurface is strictly serialized with
        // CameraX unbind() and activeFlag clearing, preventing ANativeWindow* use-after-free.
        val mainExecutor = ContextCompat.getMainExecutor(appContext)
        preview.setSurfaceProvider(mainExecutor) { request ->
            if (!activeFlag.get() || surfaceWindow == 0uL) {
                request.willNotProvideSurface()
                return@setSurfaceProvider
            }
            val surface = try {
                LibAndroid.nativeWindowToSurface(surfaceWindow)
            } catch (error: Throwable) {
                Log.w(CameraService.TAG, "nativeWindowToSurface failed", error)
                request.willNotProvideSurface()
                return@setSurfaceProvider
            }
            request.provideSurface(surface, mainExecutor) { surface.release() }
        }
        return preview
    }

    private suspend fun handleStopStreamLocked(cameraIndex: UInt, mode: UInt) {
        val removed = activeBindings.remove(BindingKey(cameraIndex, mode)) ?: return
        val remaining = activeBindings.values.toList()
        val plan = planStopStream(
            removedCameraId = removed.camera.cameraId,
            remainingCameraIds = remaining.map { it.camera.cameraId },
        )
        withContext(NonCancellable + Dispatchers.Main.immediate) {
            removed.active.set(false)
            val provider = cameraProvider
            when {
                plan.unbindAll -> {
                    provider?.unbindAll()
                    activeSessionConfigs.clear()
                    stopOrientationTracking()
                    releaseFgsLease()
                }

                plan.unbindCameraId != null -> {
                    // LifecycleCamera.unbind(SessionConfig) compares exact SessionConfig identity.
                    activeSessionConfigs.remove(plan.unbindCameraId)?.let { prevConfig ->
                        provider?.unbind(prevConfig)
                    }
                }

                plan.rebindCameraId != null && provider != null -> {
                    // LifecycleCamera.unbind(UseCase...) wraps a LegacySessionConfig and is a
                    // silent no-op for non-legacy SessionConfigs; rebind with remaining UseCases.
                    val cameraBindings = remaining.filter {
                        it.camera.cameraId == plan.rebindCameraId
                    }
                    val selector = Camera2Interop.getCameraSelectorFromCameraId(plan.rebindCameraId)
                    val rebuilt = buildCameraSessionConfig(
                        provider = provider,
                        selector = selector,
                        camera = removed.camera,
                        useCases = cameraBindings.map { it.useCase },
                        requestedFps = cameraBindings.maxOf { it.requestedFps },
                    )
                    provider.bindToLifecycle(lifecycleOwner, selector, rebuilt)
                    activeSessionConfigs[plan.rebindCameraId] = rebuilt
                }
            }
        }
        notifyIdleStateChanged()
    }

    private suspend fun handleFgsRevoked(token: Any) {
        val cutoffGen = lifecycleMutex.withLock {
            if (fgsLease?.token !== token) return
            fgsLease = null
            teardownAllBindingsLocked()
            sessionRef.get()?.currentStreamGeneration() ?: 0uL
        }
        // Tear down Rust stream entries OUTSIDE `lifecycleMutex` to preserve the strict
        // `Rust lifecycle_lock -> Kotlin lifecycleMutex` lock order and avoid AB-BA deadlocks.
        if (cutoffGen > 0uL) {
            sessionRef.get()?.forceStopStreamsUpTo(cutoffGen)
        }
        notifyIdleStateChanged()
    }

    private suspend fun teardownAllBindingsLocked() {
        val removed = activeBindings.values.toList()
        activeBindings.clear()
        withContext(NonCancellable + Dispatchers.Main.immediate) {
            for (binding in removed) {
                binding.active.set(false)
            }
            cameraProvider?.unbindAll()
            activeSessionConfigs.clear()
            stopOrientationTracking()
        }
        releaseFgsLease()
    }

    private suspend fun rollbackIfIdle() {
        if (activeBindings.isEmpty()) {
            withContext(NonCancellable + Dispatchers.Main.immediate) {
                stopOrientationTracking()
            }
            releaseFgsLease()
        }
    }

    private fun hasCameraPermission(): Boolean =
        ContextCompat.checkSelfPermission(appContext, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED

    private suspend fun ensureCameraFgsLease(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return true
        if (fgsLease != null) return true
        val token = Any()
        val revoked = AtomicBoolean(false)
        val lease = acquireForegroundService(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA,
            {
                revoked.set(true)
                sessionRef.get()?.reportStreamError(
                    UInt.MAX_VALUE,
                    0u,
                    CameraException.PermissionDenied("camera foreground service lease revoked"),
                )
                scope.launch { handleFgsRevoked(token) }
            },
        ) ?: return false
        if (revoked.get()) {
            lease.release()
            return false
        }
        fgsLease = ActiveFgsLease(token, lease)
        return true
    }

    private suspend fun releaseFgsLease() = withContext(NonCancellable) {
        val active = fgsLease ?: return@withContext
        fgsLease = null
        active.lease.release()
    }

    private fun startOrientationTracking() {
        if (orientationListener != null) return
        val listener = object : OrientationEventListener(appContext) {
            override fun onOrientationChanged(orientation: Int) {
                val nextOrient = CameraRotation.quantizeOrientationDegrees(
                    orientationDegrees = orientation,
                    previousDegrees = lastDeviceOrientation.get(),
                )
                if (lastDeviceOrientation.getAndSet(nextOrient) == nextOrient) return
                val nextSurfaceRot = CameraRotation.surfaceRotationFromOrientation(nextOrient)
                currentSurfaceRotation.set(nextSurfaceRot)
                propagateHwTransforms(nextSurfaceRot)
            }
        }
        if (listener.canDetectOrientation()) {
            listener.enable()
            orientationListener = listener
        }
    }

    private fun stopOrientationTracking() {
        orientationListener?.disable()
        orientationListener = null
    }

    private fun propagateHwTransforms(surfaceRotationDegrees: Int) {
        val session = sessionRef.get() ?: return
        for (binding in activeBindings.values) {
            if (binding.mode != MODE_HW_AHB) continue
            val rotDeg = CameraRotation.computeFrameRotationDegrees(
                sensorOrientation = binding.camera.info.sensorOrientation.toInt(),
                facing = binding.camera.info.facing,
                surfaceRotationDegrees = surfaceRotationDegrees,
            )
            session.updateStreamTransform(
                binding.camera.info.cameraIndex,
                rotDeg,
                CameraRotation.shouldMirrorHorizontal(binding.camera.info.facing),
            )
        }
    }

    private fun queryDisplaySurfaceRotation(): Int {
        val manager = appContext.getSystemService(DisplayManager::class.java)
        val display = manager?.getDisplay(Display.DEFAULT_DISPLAY)
        return CameraRotation.surfaceRotationFromDisplay(display?.rotation ?: Surface.ROTATION_0)
    }

    private suspend fun getOrInitProvider(): ProcessCameraProvider {
        cameraProvider?.let { return it }
        ensureCameraXConfigured()
        val provider = ProcessCameraProvider.awaitInstance(appContext)
        cameraProvider = provider
        return provider
    }

    @androidx.annotation.OptIn(ExperimentalCameraProviderConfiguration::class)
    private fun ensureCameraXConfigured() {
        if (!cameraXConfigured.compareAndSet(false, true)) return
        val config = CameraXConfig.Builder.fromConfig(Camera2Config.defaultConfig())
            .setCameraExecutor(CAMERA_EXECUTOR)
            .setSchedulerHandler(QueuedWork.handler)
            .build()
        try {
            ProcessCameraProvider.configureInstance(config)
        } catch (_: IllegalStateException) {
            // CameraX was already configured in this Employee process.
        }
    }

    override suspend fun close() {
        withContext(NonCancellable) {
            val session = sessionRef.getAndSet(null)
            // Unbind CameraX on Main before NativeCameraSession.shutdown() can drop ANativeWindow*.
            lifecycleMutex.withLock {
                closed = true
                teardownAllBindingsLocked()
            }
            session?.shutdown()
            scope.coroutineContext.job.cancelAndJoin()
            session?.close()
        }
    }

    companion object {
        private val CAMERA_EXECUTOR: Executor = Dispatchers.IO.asExecutor()
        private const val MODE_CPU_MEMFD: UInt = 0u
        private const val MODE_HW_AHB: UInt = 1u

        private val cameraXConfigured = AtomicBoolean(false)

        internal fun findDisplacedCameraIds(
            activeCameraIds: Collection<String>,
            targetCameraId: String,
        ): Set<String> = activeCameraIds.filterTo(LinkedHashSet()) { it != targetCameraId }

        internal fun planStopStream(
            removedCameraId: String,
            remainingCameraIds: Collection<String>,
        ): StreamStopPlan = when {
            remainingCameraIds.isEmpty() -> StreamStopPlan(
                unbindAll = true,
                unbindCameraId = null,
                rebindCameraId = null,
            )

            removedCameraId !in remainingCameraIds -> StreamStopPlan(
                unbindAll = false,
                unbindCameraId = removedCameraId,
                rebindCameraId = null,
            )

            else -> StreamStopPlan(
                unbindAll = false,
                unbindCameraId = null,
                rebindCameraId = removedCameraId,
            )
        }

        suspend fun open(
            appContext: Context,
            lifecycleOwner: LifecycleOwner,
            socketFile: File,
            cameras: List<CameraDeviceDiscovery.DiscoveredCamera>,
            parentScope: CoroutineScope,
            acquireForegroundService: suspend (Int, (() -> Unit)?) -> ForegroundLease?,
            notifyIdleStateChanged: () -> Unit,
        ): CameraSessionHost {
            val host = CameraSessionHost(
                appContext = appContext,
                lifecycleOwner = lifecycleOwner,
                parentScope = parentScope,
                acquireForegroundService = acquireForegroundService,
                notifyIdleStateChanged = notifyIdleStateChanged,
                camerasByIndex = cameras.associateBy { it.info.cameraIndex },
                idleFlag = AtomicBoolean(true),
            )
            val session = NativeCameraSession.open(
                socketPath = socketFile.absolutePath,
                devices = cameras.map { it.info },
                host = host,
            )
            return try {
                currentCoroutineContext().ensureActive()
                host.attachSession(session)
                host
            } catch (error: Throwable) {
                withContext(NonCancellable) {
                    session.shutdown()
                    session.close()
                }
                throw error
            }
        }
    }
}
