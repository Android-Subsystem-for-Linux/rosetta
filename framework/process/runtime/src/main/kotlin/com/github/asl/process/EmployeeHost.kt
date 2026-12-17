package com.github.asl.process

import com.github.asl.binder.annotations.BinderService
import com.github.asl.parcel.process.AssetFileResult
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee

/** Per-Employee handle from Boss allowing an Employee to manage its own children and assets. */
@BinderService
interface EmployeeHost {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    suspend fun stop(child: EmployeeId)

    suspend fun exited(code: Int)

    suspend fun openAssetFd(name: String): AssetFileResult
}
