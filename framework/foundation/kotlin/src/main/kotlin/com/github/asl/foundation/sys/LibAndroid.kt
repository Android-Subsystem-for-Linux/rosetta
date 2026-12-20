package com.github.asl.foundation.sys

import android.view.Surface
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer

/**
 * 经由 JNA `JNIEnv.CURRENT` 直连系统 `libandroid.so`，封装 `ANativeWindow_*` 等原生窗口互操作，
 * 避免在 Rust 原生库中导出手工 JNI 函数。
 */
object LibAndroid {
    private val library by lazy {
        NativeLibrary.getInstance("android", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
    }

    private val nativeWindowFromSurfaceFn by lazy {
        library.getFunction("ANativeWindow_fromSurface")
    }

    private val nativeWindowToSurfaceFn by lazy {
        library.getFunction("ANativeWindow_toSurface")
    }

    private val nativeWindowReleaseFn by lazy {
        library.getFunction("ANativeWindow_release")
    }

    /** 将 Java [Surface] 转为拥有 +1 引用计数的原生 `ANativeWindow*` 句柄，所有权移交调用方。 */
    fun nativeWindowFromSurface(surface: Surface): ULong {
        val pointer = nativeWindowFromSurfaceFn.invokePointer(arrayOf(JNIEnv.CURRENT, surface))
        val handle = Pointer.nativeValue(pointer)
        check(handle != 0L) { "ANativeWindow_fromSurface returned null for $surface" }
        return handle.toULong()
    }

    /** 将原生 `ANativeWindow*` 句柄包装为新的 Java [Surface]，调用方负责最终调用 `Surface.release()`。 */
    fun nativeWindowToSurface(nativeWindow: ULong): Surface {
        check(nativeWindow != 0UL) { "native ANativeWindow handle is null" }
        val result = nativeWindowToSurfaceFn.invoke(
            Surface::class.java,
            arrayOf(JNIEnv.CURRENT, Pointer(nativeWindow.toLong())),
        ) as? Surface
        return checkNotNull(result) {
            "ANativeWindow_toSurface returned null for $nativeWindow"
        }
    }

    /** 释放一个非零原生 `ANativeWindow*` 句柄的引用计数。 */
    fun nativeWindowRelease(nativeWindow: ULong) {
        if (nativeWindow != 0UL) {
            nativeWindowReleaseFn.invokeVoid(arrayOf(Pointer(nativeWindow.toLong())))
        }
    }
}
