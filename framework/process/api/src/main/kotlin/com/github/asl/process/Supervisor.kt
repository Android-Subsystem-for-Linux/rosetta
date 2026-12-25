package com.github.asl.process

import com.github.asl.binder.annotations.BinderService
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.SpawnedEmployee

/** Top-level Employee process tree entry point served by `SupervisorService`. */
@BinderService
interface Supervisor {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    /** Returns the named Employee if present; [NamedEmployee.endpoint] is null when it is DEAD. */
    suspend fun find(name: String): NamedEmployee?

    suspend fun listEmployees(): List<EmployeeInfo>

    suspend fun stopEmployee(id: EmployeeId)
}
