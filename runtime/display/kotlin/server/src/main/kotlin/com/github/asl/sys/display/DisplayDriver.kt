package com.github.asl.sys.display

import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.RoleKey
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class DisplayDriver : ContainerDriver {
    override val id: String = "display"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? {
        if (!ContainerDriver.requireEnabled(
                annotations = annotations,
                key = ANNOTATION,
                isSubcontainer = isSubcontainer,
                companionKey = VULKAN_DRIVER_ANNOTATION,
            )
        ) {
            return null
        }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                role = ROLE_KEY,
                arguments = DisplayArguments(containerId, annotations[VULKAN_DRIVER_ANNOTATION]),
                name = "display:$containerId",
            ),
        )
    }

    private companion object {
        const val ANNOTATION = "dev.asl.display"
        const val VULKAN_DRIVER_ANNOTATION = "dev.asl.display.vulkan-driver"
        val ROLE_KEY = RoleKey("display")
    }
}
