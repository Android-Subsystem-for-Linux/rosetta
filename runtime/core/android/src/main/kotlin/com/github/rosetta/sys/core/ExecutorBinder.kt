package com.github.rosetta.sys.core

import android.os.IBinder
import androidx.annotation.Keep

/** JNI bridge in libgojni.so converting a Java IBinder proxy into a +1 strong-ref AIBinder*. */
@Keep
internal object ExecutorBinder {
    @JvmStatic
    external fun nativeAdopt(binder: IBinder): Long
}
