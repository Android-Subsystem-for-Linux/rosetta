package com.github.asl.binder

import android.os.Binder
import android.os.IBinder
import kotlinx.coroutines.CoroutineScope

/** Uniform metadata and client/stub factory implemented by every KSP-generated `*Binder`. */
interface BinderServiceDescriptor<T : Any> {
    val descriptor: String

    fun asClient(binder: IBinder): T

    fun asBinder(impl: T, scope: CoroutineScope): Binder
}
