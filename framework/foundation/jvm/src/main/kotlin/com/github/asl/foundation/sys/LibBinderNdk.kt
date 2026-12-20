package com.github.asl.foundation.sys

import android.os.IBinder
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer

/**
 * 经由 JNA `JNIEnv.CURRENT` 直连系统 `libbinder_ndk.so`，完成 Java [IBinder] 与原生 `AIBinder*` 之间的翻转，
 * 避免在 Go (`libasl.core.sentry.so`) 或 Rust (`libasl.core.shim.so`) 两侧导出手工 JNI 桥接符号。
 */
object LibBinderNdk {
    private val library by lazy {
        NativeLibrary.getInstance("binder_ndk", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
    }

    private val fromJavaBinderFn by lazy {
        library.getFunction("AIBinder_fromJavaBinder")
    }

    private val toJavaBinderFn by lazy {
        library.getFunction("AIBinder_toJavaBinder")
    }

    private val decStrongFn by lazy {
        library.getFunction("AIBinder_decStrong")
    }

    /** 将 Java [IBinder] 转为拥有 +1 强引用的原生 `AIBinder*` 句柄，所有权移交调用方。 */
    fun fromJavaBinder(binder: IBinder): Long {
        val pointer = fromJavaBinderFn.invokePointer(arrayOf(JNIEnv.CURRENT, binder))
        return Pointer.nativeValue(pointer)
    }

    /** 将拥有 +1 强引用的原生 `AIBinder*` 句柄翻转为 Java [IBinder] 并释放该强引用。 */
    fun toJavaBinder(nativeBinder: ULong): IBinder {
        check(nativeBinder != 0UL) { "native AIBinder handle is null" }
        val aiBinder = Pointer(nativeBinder.toLong())
        val javaBinder = try {
            toJavaBinderFn.invoke(
                IBinder::class.java,
                arrayOf(JNIEnv.CURRENT, aiBinder),
            ) as? IBinder
        } finally {
            decStrongFn.invokeVoid(arrayOf(aiBinder))
        }
        return checkNotNull(javaBinder) {
            "AIBinder_toJavaBinder returned null IBinder for $aiBinder"
        }
    }
}
