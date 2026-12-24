package com.github.asl.container

import android.os.IBinder
import com.github.asl.parcel.process.RoleKey

/**
 * Best-effort async dispatcher used by synchronous cleanup callbacks to notify a live shared
 * singleton role without ever spawning it.
 */
fun interface SingletonDispatcher {
    fun ifRunning(roleKey: RoleKey, block: suspend (IBinder) -> Unit)

    companion object {
        val NOOP: SingletonDispatcher = SingletonDispatcher { _, _ -> }
    }
}
