package com.github.rosetta.sys.display

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class DisplayState(
    val ready: Boolean = false,
    val activeWindows: Int = 0,
    val surfaceAttached: Boolean = false,
    val width: Int = 0,
    val height: Int = 0,
    val refreshMhz: Int = 60_000,
    val gpuVendor: String = "",
    val gpuRenderer: String = "",
    val gpuVersion: String = "",
    val vulkanSupported: Boolean = false,
    val vulkanDevice: String = "",
    val vulkanVersion: String = "",
    val zinkCapable: Boolean = false,
    val videoDecodeSupported: Boolean = false,
    val pointerLocked: Boolean = false,
    val imeActive: Boolean = false,
    val idleInhibited: Boolean = false,
) : Parcelable
