package com.github.rosetta.sys.core

import android.os.IBinder
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer

/**
 * 复用 JNA `JNIEnv.CURRENT` 仅直连系统 `libbinder_ndk.so`（与 `DisplayRole` 调用 `libandroid.so` 同构），
 * 避免在 Go (`libgojni.so`) 或 Rust (`libshim.so`) 两侧额外导出手工 JNI 桥接符号。
 */
internal object NdkBinderInterop {
    private val binderNdkLibrary by lazy {
        NativeLibrary.getInstance("binder_ndk", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
    }

    private val fromJavaBinderFn by lazy {
        binderNdkLibrary.getFunction("AIBinder_fromJavaBinder")
    }

    private val toJavaBinderFn by lazy {
        binderNdkLibrary.getFunction("AIBinder_toJavaBinder")
    }

    private val decStrongFn by lazy {
        binderNdkLibrary.getFunction("AIBinder_decStrong")
    }

    /** 将 Java `IBinder` 转为拥有 +1 强引用的原生 `AIBinder*` 句柄，所有权移交调用方。 */
    fun fromJavaBinder(binder: IBinder): Long {
        val pointer = fromJavaBinderFn.invokePointer(arrayOf(JNIEnv.CURRENT, binder))
        return Pointer.nativeValue(pointer)
    }

    /** 将拥有 +1 强引用的原生 `AIBinder*` 句柄翻转为 Java `IBinder` 并释放该强引用。 */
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
