package com.github.asl.sys.graphics

import android.util.DisplayMetrics as AndroidDisplayMetrics
import kotlin.math.roundToInt

/** Shared guest-display physical size, DPI sanity guard, HiDPI scale, and refresh-rate math. */
object DisplayMetrics {
    private const val MIN_FALLBACK_DPI = 120f
    private const val MIN_SANE_DPI = 30f
    private const val MM_PER_INCH = 25.4f
    private const val MIN_REFRESH_MHZ = 30_000
    private const val MAX_REFRESH_MHZ = 240_000

    fun physicalSizeMm(widthPx: Int, heightPx: Int, dm: AndroidDisplayMetrics): Pair<Int, Int> {
        val fallbackDpi = dm.densityDpi.toFloat().coerceAtLeast(MIN_FALLBACK_DPI)
        val xdpi = if (dm.xdpi >= MIN_SANE_DPI && dm.xdpi.isFinite()) dm.xdpi else fallbackDpi
        val ydpi = if (dm.ydpi >= MIN_SANE_DPI && dm.ydpi.isFinite()) dm.ydpi else fallbackDpi
        val widthMm = (widthPx / xdpi * MM_PER_INCH).roundToInt().coerceAtLeast(1)
        val heightMm = (heightPx / ydpi * MM_PER_INCH).roundToInt().coerceAtLeast(1)
        return widthMm to heightMm
    }

    fun defaultHiDpiScale(density: Float): Float = when {
        density >= 2.25f -> 2.0f
        density >= 1.5f -> 1.5f
        else -> 1.0f
    }

    fun refreshRateMilliHz(refreshHz: Float): Int =
        (refreshHz * 1000f).roundToInt().coerceIn(MIN_REFRESH_MHZ, MAX_REFRESH_MHZ)
}
