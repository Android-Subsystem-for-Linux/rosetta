package com.github.asl.process

import com.github.asl.binder.annotations.BinderService
import com.github.asl.process.parcel.AssetFileResult
import com.github.asl.process.parcel.EmployeeId
import com.github.asl.process.parcel.EmployeeRequest
import com.github.asl.process.parcel.SpawnedEmployee

/** Per-Employee handle from Boss allowing an Employee to manage its own children and assets. */
@BinderService
interface EmployeeHost {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    suspend fun stop(child: EmployeeId)

    suspend fun exited(code: Int)

    suspend fun openAssetFd(name: String): AssetFileResult
}
