package com.github.asl.sys.camera

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.os.Build
import android.util.Log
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
import androidx.camera.core.UseCase
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ExperimentalCameraProviderConfiguration
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.core.content.ContextCompat
import com.github.asl.compat.jna.LibAndroid
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ForegroundLease
import com.github.asl.sys.camera.bindings.CameraCallbacks
import com.github.asl.sys.camera.bindings.NativeCameraCommand
import com.github.asl.sys.camera.bindings.NativeCameraSession
import com.github.asl.sys.camera.bindings.NativeCpuFrameMeta
import java.io.File
import java.nio.Buffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Coordinates one native [NativeCameraSession] with lazy CameraX binding, live runtime `CAMERA`
 * permission checks, on-demand `FOREGROUND_SERVICE_TYPE_CAMERA` leasing, and streaming-only
 * [OrientationEventListener] tracking inside a single serialized actor coroutine.
 */
internal class CameraSessionHost private constructor(
    private val appContext: Context,
    private val environment: EmployeeEnvironment,
    private val session: NativeCameraSession,
    private val camerasByIndex: Map<UInt, CameraDeviceDiscovery.DiscoveredCamera>,
    private val idleFlag: AtomicBoolean,
) {
    private data class BindingKey(val cameraIndex: UInt, val mode: UInt)

    private class ActiveBinding(
        val camera: CameraDeviceDiscovery.DiscoveredCamera,
        val mode: UInt,
        val useCase: UseCase,
        val active: AtomicBoolean = AtomicBoolean(true),
    )

    private class ActiveFgsLease(val token: Any, val lease: ForegroundLease)

    private sealed interface HostEvent {
        data class Command(val command: NativeCameraCommand) : HostEvent

        data class FgsRevoked(val token: Any) : HostEvent
    }

    private val scope = CoroutineScope(
        environment.scope.coroutineContext + SupervisorJob(environment.scope.coroutineContext.job),
    )
    private val events = Channel<HostEvent>(Channel.UNLIMITED)
    private val cameraExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "asl-camera-exec").apply { isDaemon = true }
    }
    private val analyzerExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "asl-camera-analyzer").apply { isDaemon = true }
    }
    private val activeBindings = ConcurrentHashMap<BindingKey, ActiveBinding>()
    private val lastDeviceOrientation = AtomicInteger(0)
    private val currentSurfaceRotation = AtomicInteger(0)

    private var cameraProvider: ProcessCameraProvider? = null
    private var fgsLease: ActiveFgsLease? = null
    private var orientationListener: OrientationEventListener? = null

    val isIdle: Boolean
        get() = idleFlag.get()

    init {
        scope.launch { readCommandsLoop() }
        scope.launch { runActorLoop() }
    }

    private suspend fun readCommandsLoop() {
        try {
            while (true) {
                val cmd = session.nextCommand() ?: break
                events.send(HostEvent.Command(cmd))
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Exception) {
            Log.w(CameraTrade.TAG, "Camera command reader failed", error)
        } finally {
            session.hostClosed()
            events.close()
        }
    }

    private suspend fun runActorLoop() {
        try {
            for (event in events) {
                when (event) {
                    is HostEvent.Command -> handleCommand(event.command)
                    is HostEvent.FgsRevoked -> handleFgsRevoked(event.token)
                }
            }
        } finally {
            withContext(NonCancellable) { teardownAllBindings() }
        }
    }

    private suspend fun handleCommand(cmd: NativeCameraCommand) {
        when (cmd) {
            is NativeCameraCommand.StartStream -> {
                val status = handleStartStream(cmd)
                session.completeCommand(cmd.requestId, status)
            }

            is NativeCameraCommand.StopStream -> {
                handleStopStream(cmd.cameraIndex, cmd.mode)
                session.completeCommand(cmd.requestId, 0)
            }
        }
    }

    private suspend fun handleStartStream(cmd: NativeCameraCommand.StartStream): Int {
        val camera = camerasByIndex[cmd.cameraIndex] ?: return -ERRNO_ENODEV
        if (!hasCameraPermission()) {
            Log.w(CameraTrade.TAG, "Camera permission denied for camera ${cmd.cameraIndex}")
            return -ERRNO_EACCES
        }
        if (!ensureCameraFgsLease()) {
            Log.w(CameraTrade.TAG, "Camera foreground service lease denied")
            return -ERRNO_EACCES
        }

        val key = BindingKey(cmd.cameraIndex, cmd.mode)
        if (activeBindings.containsKey(key)) {
            return 0
        }

        return try {
            val useCase = bindCameraUseCase(camera, cmd)
            activeBindings[key] = useCase
            if (activeBindings.size == 1) {
                withContext(Dispatchers.Main.immediate) { startOrientationTracking() }
            }
            0
        } catch (cancel: CancellationException) {
            rollbackIfIdle()
            throw cancel
        } catch (error: SecurityException) {
            Log.w(CameraTrade.TAG, "CameraX security failure on camera ${cmd.cameraIndex}", error)
            rollbackIfIdle()
            -ERRNO_EACCES
        } catch (error: CameraUnavailableException) {
            Log.w(CameraTrade.TAG, "Camera ${cmd.cameraIndex} unavailable", error)
            rollbackIfIdle()
            -ERRNO_EBUSY
        } catch (error: IllegalArgumentException) {
            Log.w(CameraTrade.TAG, "Camera ${cmd.cameraIndex} bind rejected", error)
            rollbackIfIdle()
            -ERRNO_EBUSY
        } catch (error: Exception) {
            Log.w(CameraTrade.TAG, "Camera ${cmd.cameraIndex} start failed", error)
            rollbackIfIdle()
            -ERRNO_EIO
        }
    }

    private suspend fun bindCameraUseCase(
        camera: CameraDeviceDiscovery.DiscoveredCamera,
        cmd: NativeCameraCommand.StartStream,
    ): ActiveBinding {
        val surfaceRot = queryDisplaySurfaceRotation()
        currentSurfaceRotation.set(surfaceRot)
        lastDeviceOrientation.set((360 - surfaceRot) % 360)

        return withContext(Dispatchers.Main.immediate) {
            val provider = getOrInitProvider()
            val selector = Camera2Interop.getCameraSelectorFromCameraId(camera.cameraId)
            val activeFlag = AtomicBoolean(true)
            val useCase = when (cmd.mode) {
                MODE_CPU_MEMFD -> buildImageAnalysis(camera, cmd.width.toInt(), cmd.height.toInt())

                MODE_HW_AHB -> {
                    val rotDeg = CameraRotation.computeFrameRotationDegrees(
                        sensorOrientation = camera.info.sensorOrientation.toInt(),
                        facing = camera.info.facing,
                        surfaceRotationDegrees = surfaceRot,
                    )
                    session.updateStreamTransform(
                        cmd.cameraIndex,
                        rotDeg,
                        CameraRotation.shouldMirrorHorizontal(camera.info.facing),
                    )
                    buildPreview(
                        width = cmd.width.toInt(),
                        height = cmd.height.toInt(),
                        surfaceWindow = cmd.surfaceWindow,
                        activeFlag = activeFlag,
                    )
                }

                else -> throw IllegalArgumentException("Unsupported stream mode ${cmd.mode}")
            }
            provider.bindToLifecycle(environment.lifecycleOwner, selector, useCase)
            ActiveBinding(
                camera = camera,
                mode = cmd.mode,
                useCase = useCase,
                active = activeFlag,
            )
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
            Log.w(CameraTrade.TAG, "CPU camera frame delivery failed", error)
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
        preview.setSurfaceProvider(cameraExecutor) { request ->
            if (!activeFlag.get() || surfaceWindow == 0uL) {
                request.willNotProvideSurface()
                return@setSurfaceProvider
            }
            val surface = try {
                LibAndroid.nativeWindowToSurface(surfaceWindow)
            } catch (error: Throwable) {
                Log.w(CameraTrade.TAG, "nativeWindowToSurface failed", error)
                request.willNotProvideSurface()
                return@setSurfaceProvider
            }
            request.provideSurface(surface, cameraExecutor) { surface.release() }
        }
        return preview
    }

    private suspend fun handleStopStream(cameraIndex: UInt, mode: UInt) {
        val removed = activeBindings.remove(BindingKey(cameraIndex, mode)) ?: return
        removed.active.set(false)
        withContext(Dispatchers.Main.immediate) {
            val provider = cameraProvider
            if (activeBindings.isEmpty()) {
                provider?.unbindAll()
                stopOrientationTracking()
                releaseFgsLease()
            } else {
                provider?.unbind(removed.useCase)
            }
        }
        environment.notifyIdleStateChanged()
    }

    private suspend fun handleFgsRevoked(token: Any) {
        if (fgsLease?.token !== token) return
        fgsLease = null
        teardownAllBindings()
        environment.notifyIdleStateChanged()
    }

    private suspend fun teardownAllBindings() {
        for (binding in activeBindings.values) {
            binding.active.set(false)
        }
        activeBindings.clear()
        withContext(Dispatchers.Main.immediate) {
            cameraProvider?.unbindAll()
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
        val lease = environment.acquireForegroundService(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA,
            onRevoked = {
                revoked.set(true)
                session.reportStreamError(UInt.MAX_VALUE, 0u, -ERRNO_EACCES)
                events.trySend(HostEvent.FgsRevoked(token))
            },
        ) ?: return false
        if (revoked.get()) {
            lease.release()
            return false
        }
        fgsLease = ActiveFgsLease(token, lease)
        return true
    }

    private suspend fun releaseFgsLease() {
        val active = fgsLease ?: return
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
            .setCameraExecutor(cameraExecutor)
            .build()
        try {
            ProcessCameraProvider.configureInstance(config)
        } catch (_: IllegalStateException) {
            // CameraX was already configured in this Employee process.
        }
    }

    suspend fun close() = withContext(NonCancellable) {
        session.shutdown()
        events.close()
        scope.coroutineContext.job.cancelAndJoin()
        session.hostClosed()
        session.close()
        analyzerExecutor.shutdown()
        cameraExecutor.shutdown()
    }

    companion object {
        private const val MODE_CPU_MEMFD: UInt = 0u
        private const val MODE_HW_AHB: UInt = 1u
        private const val ERRNO_EIO: Int = 5
        private const val ERRNO_EACCES: Int = 13
        private const val ERRNO_EBUSY: Int = 16
        private const val ERRNO_ENODEV: Int = 19

        private val cameraXConfigured = AtomicBoolean(false)

        suspend fun open(
            socketFile: File,
            cameras: List<CameraDeviceDiscovery.DiscoveredCamera>,
            environment: EmployeeEnvironment,
        ): CameraSessionHost {
            val appContext = environment.context.applicationContext
            val idleFlag = AtomicBoolean(true)
            val callbacks = object : CameraCallbacks {
                override fun onActiveStreamsChanged(activeCount: UInt) {
                    idleFlag.set(activeCount == 0u)
                    environment.notifyIdleStateChanged()
                }
            }
            val session = NativeCameraSession.open(
                socketPath = socketFile.absolutePath,
                devices = cameras.map { it.info },
                callbacks = callbacks,
            )
            return try {
                currentCoroutineContext().ensureActive()
                CameraSessionHost(
                    appContext = appContext,
                    environment = environment,
                    session = session,
                    camerasByIndex = cameras.associateBy { it.info.cameraIndex },
                    idleFlag = idleFlag,
                )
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
