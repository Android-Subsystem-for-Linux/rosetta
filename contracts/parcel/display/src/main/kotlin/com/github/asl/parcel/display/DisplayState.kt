package com.github.asl.parcel.display

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class DisplayState(
    val ready: Boolean = false,
    val kmsActive: Boolean = false,
    val surfaceAttached: Boolean = false,
    val firstFramePresented: Boolean = false,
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
    val imeActive: Boolean = false,
    val imeHasCursorRect: Boolean = false,
    val imeCursorX: Float = 0f,
    val imeCursorY: Float = 0f,
    val imeCursorWidth: Float = 0f,
    val imeCursorHeight: Float = 0f,
    val imeInsetsReserved: Boolean = false,
    val imeContentPurpose: Int = 0,
    val idleInhibited: Boolean = false,
    val safeAreaSupport: SafeAreaSupport = SafeAreaSupport.UNKNOWN,
) : Parcelable
