package com.github.asl.container

import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmployeeType

/** Auxiliary Employee launch plan returned by a [ContainerDriver] for a container or subcontainer. */
sealed interface DriverPlan {
    /** Ensures a process-wide shared singleton Employee is running. */
    data class SharedSingleton(val type: EmployeeType, val optional: Boolean = false) : DriverPlan

    /** Spawns a per-container child Employee bound to the parent Sentry's lifetime. */
    data class PerContainer(val request: EmployeeRequest) : DriverPlan
}
