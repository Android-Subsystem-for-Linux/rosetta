package com.github.asl.parcel.hosted

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Launch arguments for an Executor Employee. */
@Parcelize
@Serializable
data class ExecutorArguments(val nativeThreads: Int) : Parcelable {
    init {
        require(nativeThreads in 1..MAX_NATIVE_THREADS)
    }

    companion object {
        private const val MAX_NATIVE_THREADS = 128
    }
}
