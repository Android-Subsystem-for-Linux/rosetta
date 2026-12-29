package com.github.asl.sys.graphics.client

import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import androidx.core.content.ContextCompat
import com.github.asl.sys.graphics.DisplayMetrics
import com.github.asl.sys.graphics.GraphicsControl
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Single owner of generation-guarded `GraphicsControl` surface attachment and hot display
 * reconfiguration across Phone (`mSurfaceView`) and External ([ExternalDisplayPresentation]).
 *
 * All phone attach, detach, and display-metrics entry points are strictly gated by
 * `!isProjectingExternal()` so phone rotation or resume never reclaims the active external output.
 */
internal class DisplaySurfaceCoordinator(
    private val activity: DisplayActivity,
    private val scope: CoroutineScope,
    private val detachScope: CoroutineScope,
    private val externalMonitor: ExternalDisplayMonitor,
    initialScale: Float,
    private val endpointProvider: () -> GraphicsControl?,
    private val isProjectingExternal: () -> Boolean,
) : AutoCloseable {
    private data class SurfaceAttachment(
        val surface: Surface,
        val surfaceWidth: Int,
        val surfaceHeight: Int,
        val kmsWidth: Int,
        val kmsHeight: Int,
        val refreshMhz: Int,
        val scale: Float,
        val physWidthMm: Int,
        val physHeightMm: Int,
        val isExternal: Boolean,
        val generation: Long = NO_GENERATION,
    )

    private var displayChangeHandle: AutoCloseable? = null
    private var attachSurfaceJob: Job? = null
    private var configureDisplayJob: Job? = null
    private var surfaceAttachment: SurfaceAttachment? = null
    private var phoneScale = initialScale

    fun start() {
        if (displayChangeHandle == null) {
            displayChangeHandle = externalMonitor.addOnDisplayChangedListener(::onDisplayChanged)
        }
    }

    fun attachExternalSurface(surface: Surface, plan: ExternalDisplayPolicy.ResolvedExternalPlan) {
        if (!isProjectingExternal()) return
        val previous = surfaceAttachment
        if (previous != null &&
            previous.isExternal &&
            previous.surface === surface &&
            previous.surfaceWidth == plan.surfaceWidth &&
            previous.surfaceHeight == plan.surfaceHeight &&
            previous.kmsWidth == plan.kmsWidth &&
            previous.kmsHeight == plan.kmsHeight &&
            previous.refreshMhz == plan.refreshMhz &&
            previous.scale == plan.scale &&
            previous.physWidthMm == plan.physWidthMm &&
            previous.physHeightMm == plan.physHeightMm &&
            previous.generation != NO_GENERATION
        ) {
            return
        }
        if (previous != null &&
            previous.generation != NO_GENERATION &&
            (previous.surface !== surface || !previous.isExternal)
        ) {
            detachSurfaceBlocking()
        }
        surfaceAttachment = SurfaceAttachment(
            surface = surface,
            surfaceWidth = plan.surfaceWidth,
            surfaceHeight = plan.surfaceHeight,
            kmsWidth = plan.kmsWidth,
            kmsHeight = plan.kmsHeight,
            refreshMhz = plan.refreshMhz,
            scale = plan.scale,
            physWidthMm = plan.physWidthMm,
            physHeightMm = plan.physHeightMm,
            isExternal = true,
        )
        attachCurrentSurface()
    }

    fun configureExternalDisplay(plan: ExternalDisplayPolicy.ResolvedExternalPlan) {
        if (!isProjectingExternal()) return
        val current = surfaceAttachment
        if (current == null || !current.isExternal) return
        if (current.kmsWidth == plan.kmsWidth &&
            current.kmsHeight == plan.kmsHeight &&
            current.refreshMhz == plan.refreshMhz &&
            current.scale == plan.scale &&
            current.physWidthMm == plan.physWidthMm &&
            current.physHeightMm == plan.physHeightMm
        ) {
            return
        }
        surfaceAttachment = current.copy(
            kmsWidth = plan.kmsWidth,
            kmsHeight = plan.kmsHeight,
            refreshMhz = plan.refreshMhz,
            scale = plan.scale,
            physWidthMm = plan.physWidthMm,
            physHeightMm = plan.physHeightMm,
        )
        val target = endpointProvider() ?: return
        val pendingAttach = attachSurfaceJob
        configureDisplayJob?.cancel()
        configureDisplayJob = scope.launch {
            pendingAttach?.join()
            try {
                target.configureDisplay(
                    plan.kmsWidth,
                    plan.kmsHeight,
                    plan.refreshMhz,
                    plan.scale,
                    plan.physWidthMm,
                    plan.physHeightMm,
                )
            } catch (error: RemoteException) {
                Log.w(TAG, "configureDisplay failed", error)
            }
        }
    }

    fun onPhoneSurfaceAvailable(surface: Surface, width: Int, height: Int): Boolean {
        if (isProjectingExternal()) return false
        val previous = surfaceAttachment
        if (previous != null &&
            !previous.isExternal &&
            previous.surface === surface &&
            previous.surfaceWidth == width &&
            previous.surfaceHeight == height &&
            previous.generation != NO_GENERATION
        ) {
            return false
        }
        if (previous != null &&
            previous.generation != NO_GENERATION &&
            (previous.surface !== surface || previous.isExternal)
        ) {
            detachSurfaceBlocking()
        }
        val sizeChanged = previous == null ||
            previous.isExternal ||
            previous.surfaceWidth != width ||
            previous.surfaceHeight != height
        val (physW, physH) = phonePhysicalSizeMm(width, height)
        surfaceAttachment = SurfaceAttachment(
            surface = surface,
            surfaceWidth = width,
            surfaceHeight = height,
            kmsWidth = width,
            kmsHeight = height,
            refreshMhz = phoneRefreshMhz(),
            scale = phoneScale,
            physWidthMm = physW,
            physHeightMm = physH,
            isExternal = false,
        )
        attachCurrentSurface()
        return sizeChanged
    }

    /** Detaches the phone surface synchronously, ignoring the call while projecting externally. */
    fun detachPhoneSurfaceBlocking() {
        if (isProjectingExternal() || surfaceAttachment?.isExternal == true) return
        detachSurfaceBlocking()
    }

    /** Detaches the external surface synchronously inside [ExternalDisplayPresentation]. */
    fun detachExternalSurfaceBlocking() {
        if (surfaceAttachment?.isExternal != true) return
        detachSurfaceBlocking()
    }

    /**
     * Synchronously detaches the active remote surface before Android tears down its
     * cross-process `ANativeWindow` or before switching outputs.
     */
    fun detachSurfaceBlocking() {
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        configureDisplayJob?.cancel()
        configureDisplayJob = null
        val previous = surfaceAttachment
        surfaceAttachment = null
        val target = endpointProvider() ?: return
        val generation = previous?.generation ?: NO_GENERATION
        if (generation != NO_GENERATION) {
            runBlocking(Dispatchers.IO) {
                detachRemoteSurface(target, generation)
            }
        }
    }

    /** Non-blocking phone surface detach for asynchronous surface-slot null emissions. */
    suspend fun onPhoneSurfaceDestroyed() {
        if (isProjectingExternal() || surfaceAttachment?.isExternal == true) return
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        val previous = surfaceAttachment
        surfaceAttachment = null
        val target = endpointProvider() ?: return
        val generation = previous?.generation ?: NO_GENERATION
        if (generation != NO_GENERATION) {
            detachRemoteSurface(target, generation)
        }
    }

    fun reattachIfNeeded() {
        val current = surfaceAttachment ?: return
        if (current.isExternal != isProjectingExternal()) return
        if (endpointProvider() != null && current.generation == NO_GENERATION) {
            attachCurrentSurface()
        }
    }

    fun onEndpointConnected() = attachCurrentSurface()

    fun onEndpointDisconnected(endpoint: GraphicsControl) {
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        configureDisplayJob?.cancel()
        configureDisplayJob = null
        val current = surfaceAttachment
        val detachGen = if (current != null && current.generation != NO_GENERATION) {
            surfaceAttachment = current.copy(generation = NO_GENERATION)
            current.generation
        } else {
            NO_GENERATION
        }
        if (detachGen != NO_GENERATION) {
            detachScope.launch {
                detachRemoteSurface(endpoint, detachGen)
            }
        }
    }

    fun updatePhoneScale(scale: Float) {
        phoneScale = scale
        if (isProjectingExternal()) return
        surfaceAttachment?.takeIf { !it.isExternal }?.let {
            surfaceAttachment = it.copy(scale = scale)
        }
        val target = endpointProvider() ?: return
        try {
            target.updateScale(scale)
        } catch (_: RemoteException) {
        }
    }

    override fun close() {
        attachSurfaceJob?.cancel()
        attachSurfaceJob = null
        configureDisplayJob?.cancel()
        configureDisplayJob = null
        displayChangeHandle?.close()
        displayChangeHandle = null
        surfaceAttachment = null
    }

    private fun onDisplayChanged(displayId: Int) {
        if (displayId != ExternalDisplayPolicy.currentActivityDisplayId(activity) ||
            isProjectingExternal()
        ) {
            return
        }
        val current = surfaceAttachment ?: return
        if (current.isExternal || current.surfaceWidth <= 0 || current.surfaceHeight <= 0) {
            return
        }
        val target = endpointProvider() ?: return
        val refreshMhz = phoneRefreshMhz()
        val (physW, physH) = phonePhysicalSizeMm(current.surfaceWidth, current.surfaceHeight)
        try {
            target.updateDisplayMetrics(refreshMhz, physW, physH)
        } catch (_: RemoteException) {
        }
    }

    private fun attachCurrentSurface() {
        val current = surfaceAttachment ?: return
        if (current.isExternal != isProjectingExternal()) return
        val target = endpointProvider() ?: return
        if (!current.surface.isValid || current.surfaceWidth <= 0 || current.surfaceHeight <= 0) {
            return
        }
        val gen = surfaceGeneration.incrementAndGet()
        val updated = if (current.isExternal) {
            current.copy(generation = gen)
        } else {
            val (physW, physH) = phonePhysicalSizeMm(current.surfaceWidth, current.surfaceHeight)
            current.copy(
                refreshMhz = phoneRefreshMhz(),
                scale = phoneScale,
                physWidthMm = physW,
                physHeightMm = physH,
                generation = gen,
            )
        }
        surfaceAttachment = updated
        attachSurfaceJob?.cancel()
        attachSurfaceJob = scope.launch {
            try {
                target.attachSurface(
                    updated.surface,
                    updated.surfaceWidth,
                    updated.surfaceHeight,
                    updated.kmsWidth,
                    updated.kmsHeight,
                    updated.refreshMhz,
                    updated.scale,
                    updated.physWidthMm,
                    updated.physHeightMm,
                    updated.isExternal,
                    gen,
                )
            } catch (error: RemoteException) {
                Log.w(TAG, "attachSurface failed (generation=$gen)", error)
            }
        }
    }

    private suspend fun detachRemoteSurface(target: GraphicsControl, generation: Long) {
        try {
            withTimeoutOrNull(DETACH_TIMEOUT) {
                target.detachSurface(generation)
            }
        } catch (error: RemoteException) {
            Log.w(TAG, "detachSurface failed (generation=$generation)", error)
        }
    }

    private fun phoneRefreshMhz(): Int {
        val d = ContextCompat.getDisplayOrDefault(activity)
        val hz = d.mode?.refreshRate ?: 60f
        return DisplayMetrics.refreshRateMilliHz(hz)
    }

    private fun phonePhysicalSizeMm(widthPx: Int, heightPx: Int): Pair<Int, Int> {
        val dm = activity.resources.displayMetrics
        return ExternalDisplayPolicy.sanitizePhonePhysicalSizeMm(
            widthPx = widthPx,
            heightPx = heightPx,
            rawXdpi = dm.xdpi,
            rawYdpi = dm.ydpi,
            densityDpi = dm.densityDpi,
        )
    }

    private companion object {
        const val TAG = "DisplaySurface"
        const val NO_GENERATION = -1L
        val DETACH_TIMEOUT = 150.milliseconds
        val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())
    }
}
