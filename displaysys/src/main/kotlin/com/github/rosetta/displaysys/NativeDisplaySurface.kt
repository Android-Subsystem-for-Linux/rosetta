package com.github.rosetta.displaysys

import android.view.Surface

internal object NativeDisplaySurface {
    init {
        System.loadLibrary("rosetta_display")
    }

    /**
     * Converts an Android [Surface] into an owned native `ANativeWindow*` pointer encoded as [ULong].
     * Ownership transfers to [NativeDisplaySession.attachWindow].
     */
    fun fromSurface(surface: Surface): ULong {
        val ptr = nativeFromSurface(surface)
        check(ptr != 0L) { "ANativeWindow_fromSurface returned null for $surface" }
        return ptr.toULong()
    }

    @JvmStatic
    private external fun nativeFromSurface(surface: Surface): Long
}
