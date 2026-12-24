package com.github.asl.container

import android.os.IBinder
import com.github.asl.parcel.process.RoleKey

/** Non-spawning lookup for currently running shared singleton role endpoints. */
fun interface SingletonPeeker {
    suspend fun peek(roleKey: RoleKey): IBinder?
}
