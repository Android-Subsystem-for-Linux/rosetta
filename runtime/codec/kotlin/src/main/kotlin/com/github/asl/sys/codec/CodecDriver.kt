package com.github.asl.sys.codec

import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.RoleKey
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CodecDriver : ContainerDriver {
    override val id: String = "codec"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = when (ContainerDriver.parseBooleanFlag(annotations, ANNOTATION)) {
        true -> {
            require(!isSubcontainer) { "Subcontainers cannot enable $ANNOTATION" }
            DriverPlan.SharedSingleton(ROLE_KEY, optional = false)
        }

        false -> null

        null -> if (!isSubcontainer && annotations[GRAPHICS_ANNOTATION] == "true") {
            DriverPlan.SharedSingleton(ROLE_KEY, optional = true)
        } else {
            null
        }
    }

    private companion object {
        const val ANNOTATION = "dev.asl.codec"
        const val GRAPHICS_ANNOTATION = "dev.asl.graphics"
        val ROLE_KEY = RoleKey("codec")
    }
}
