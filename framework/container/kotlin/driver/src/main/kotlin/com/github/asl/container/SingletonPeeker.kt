package com.github.asl.container

import android.os.IBinder
import com.github.asl.parcel.process.EmployeeType

/** Non-spawning lookup for currently running shared singleton Employee endpoints. */
fun interface SingletonPeeker {
    suspend fun peek(type: EmployeeType): IBinder?
}
