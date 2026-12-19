package com.github.asl.process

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
}
