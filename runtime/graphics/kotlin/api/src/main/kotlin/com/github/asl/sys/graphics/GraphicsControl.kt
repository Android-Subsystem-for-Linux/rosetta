package com.github.asl.sys.graphics

import android.os.ParcelFileDescriptor
import android.view.Surface
import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.parcel.graphics.DisplayState

@BinderService
interface GraphicsControl {
    fun socketDirectory(): String

    fun state(): DisplayState

    fun openInputChannel(): ParcelFileDescriptor

    suspend fun attachSurface(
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
    )

    /** Reconfigures guest KMS mode, scale, and physical size without recreating the surface. */
    suspend fun configureDisplay(
        kmsWidth: Int,
        kmsHeight: Int,
        refreshMhz: Int,
        scale: Float,
        physWidthMm: Int,
        physHeightMm: Int,
    )

    suspend fun detachSurface(generation: Long)

    @Oneway
    fun updateScale(scale: Float)

    @Oneway
    fun updateDisplayMetrics(refreshMhz: Int, physWidthMm: Int, physHeightMm: Int)

    /** Surface-pixel physical cutout safe area (zeroed in AVOID mode) forwarded to guest agents. */
    @Oneway
    fun updateSafeArea(topPx: Int, bottomPx: Int, leftPx: Int, rightPx: Int)

    @Oneway
    fun setViewport(zoom: Float, panX: Float, panY: Float)

    @Oneway
    fun setImeOcclusion(bottomFraction: Float)

    suspend fun setClipboard(mimeType: String, data: ByteArray)

    fun registerListener(listener: GraphicsSessionListener)

    fun unregisterListener(listener: GraphicsSessionListener)
}
