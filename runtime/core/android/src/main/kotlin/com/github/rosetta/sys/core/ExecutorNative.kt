package com.github.rosetta.sys.core

import android.os.IBinder
import androidx.annotation.Keep

@Keep
internal object ExecutorNative {
    init {
        System.loadLibrary("shim")
    }

    @JvmStatic
    external fun nativeCreateEndpoint(maxThreads: Int, trustedUid: Int, cacheDir: String): IBinder?
}
