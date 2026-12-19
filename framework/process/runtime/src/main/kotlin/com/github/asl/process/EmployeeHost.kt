package com.github.asl.process

import android.os.IBinder
import com.github.asl.binder.annotations.BinderService
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey

/** Per-Employee handle from Boss allowing an Employee to manage its own children. */
@BinderService
interface EmployeeHost {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    /** Ensures an on-demand shared top-level singleton [trade] is running and ready. */
    suspend fun ensureSingleton(trade: TradeKey): SpawnedEmployee

    suspend fun stop(child: EmployeeId)

    suspend fun exited(code: Int)

    /**
     * Leases Android [android.content.pm.ServiceInfo] `FOREGROUND_SERVICE_TYPE_*` flags on
     * [BossService] tied to [token]'s Binder liveness. Returns false if Android rejects promotion.
     */
    suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean

    /** Releases any dynamic foreground-service lease associated with [token]. */
    suspend fun releaseForegroundService(token: IBinder)
}
