package com.github.asl.container

import android.os.IBinder
import com.github.asl.parcel.process.EmployeeType

/**
 * Best-effort async dispatcher used by synchronous cleanup callbacks to notify a live shared
 * singleton Employee without ever spawning it.
 */
fun interface SingletonDispatcher {
    fun ifRunning(type: EmployeeType, block: suspend (IBinder) -> Unit)

    companion object {
        val NOOP: SingletonDispatcher = SingletonDispatcher { _, _ -> }
    }
}
