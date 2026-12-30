package com.github.asl.sys.codec

import com.github.asl.container.ContainerAnnotations
import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.EmployeeType
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CodecDriver : ContainerDriver {
    override val id: String = "codec"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? =
        when (ContainerDriver.parseBooleanFlag(annotations, ContainerAnnotations.CODEC)) {
            true -> {
                require(!isSubcontainer) {
                    "Subcontainers cannot enable ${ContainerAnnotations.CODEC}"
                }
                DriverPlan.SharedSingleton(EMPLOYEE_TYPE, optional = false)
            }

            false -> null

            null -> if (!isSubcontainer && annotations[ContainerAnnotations.GRAPHICS] == "true") {
                DriverPlan.SharedSingleton(EMPLOYEE_TYPE, optional = true)
            } else {
                null
            }
        }

    private companion object {
        val EMPLOYEE_TYPE = EmployeeType("codec")
    }
}
