package com.github.asl.process

import com.github.asl.binder.annotations.BinderService
import com.github.asl.process.parcel.EmployeeId
import com.github.asl.process.parcel.EmployeeInfo
import com.github.asl.process.parcel.EmployeeRequest
import com.github.asl.process.parcel.NamedEmployee
import com.github.asl.process.parcel.SpawnedEmployee

/** Top-level Employee process tree entry point served by [BossService]. */
@BinderService
interface Boss {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    /** Returns the named Employee if present; [NamedEmployee.endpoint] is null when it is DEAD. */
    suspend fun find(name: String): NamedEmployee?

    suspend fun listEmployees(): List<EmployeeInfo>

    suspend fun stopEmployee(id: EmployeeId)
}
