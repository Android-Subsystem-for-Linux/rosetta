package com.github.asl.process

import android.os.IBinder
import com.github.asl.binder.annotations.BinderService
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.SpawnedEmployee

/** Per-Employee handle from Supervisor allowing an Employee to manage its own children. */
@BinderService
interface EmployeeHost {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    /** Ensures an on-demand shared top-level singleton [type] is running and ready. */
    suspend fun ensureSingleton(type: EmployeeType): SpawnedEmployee

    /** Returns the endpoint Binder of a live READY shared singleton [type], or null without spawning it. */
    suspend fun peekSingleton(type: EmployeeType): IBinder?

    suspend fun stop(child: EmployeeId)

    suspend fun exited(code: Int)

    /**
     * Leases Android [android.content.pm.ServiceInfo] `FOREGROUND_SERVICE_TYPE_*` flags on
     * `SupervisorService` tied to [token]'s Binder liveness. Returns false if Android rejects
     * promotion.
     */
    suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean

    /** Releases any dynamic foreground-service lease associated with [token]. */
    suspend fun releaseForegroundService(token: IBinder)
}
