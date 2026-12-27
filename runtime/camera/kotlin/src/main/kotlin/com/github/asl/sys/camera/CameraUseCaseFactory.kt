package com.github.asl.sys.camera

import android.content.Context
import android.util.Log
import android.util.Range
import android.util.Size
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.SessionConfig
import androidx.camera.core.UseCase
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.core.content.ContextCompat
import com.github.asl.foundation.os.LibAndroid
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Stateless builders for CameraX 1.7.0 `SessionConfig`, `ImageAnalysis`, and `Preview` use cases
 * backing [CameraSessionHost].
 */
internal object CameraUseCaseFactory {
    fun buildSessionConfig(
        provider: ProcessCameraProvider,
        selector: CameraSelector,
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

    fun buildImageAnalysis(
        width: Int,
        height: Int,
        analyzerExecutor: Executor,
        onFrame: (ImageProxy) -> Unit,
    ): ImageAnalysis {
        val selector = resolutionSelector(width, height)
        val analysis = ImageAnalysis.Builder()
            .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .setOutputImageRotationEnabled(false)
            .setResolutionSelector(selector)
            .build()
        analysis.setAnalyzer(analyzerExecutor, onFrame)
        return analysis
    }

    fun buildPreview(
        appContext: Context,
        width: Int,
        height: Int,
        surfaceWindow: ULong,
        activeFlag: AtomicBoolean,
    ): Preview {
        val preview = Preview.Builder()
            .setResolutionSelector(resolutionSelector(width, height))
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

    private fun resolutionSelector(width: Int, height: Int): ResolutionSelector =
        ResolutionSelector.Builder()
            .setResolutionStrategy(
                ResolutionStrategy(
                    Size(width, height),
                    ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER,
                ),
            )
            .build()
}
