package com.github.asl.process

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.parcel.process.EmployeeConnection
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRef

/** Process-level control channel exposed by [EmployeeService] to Supervisor. */
@BinderService
interface EmployeeControl {
    suspend fun connect(): EmployeeConnection

    suspend fun attachHost(host: EmployeeHost)

    suspend fun children(): List<EmployeeRef>

    suspend fun trim()

    /** Matches [expectedId] against the Employee's birth ID before terminating the process. */
    @Oneway
    fun stop(expectedId: EmployeeId)
}
