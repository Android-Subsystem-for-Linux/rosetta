package com.github.asl.sys.graphics

import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.RoleKey
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class GraphicsDriver : ContainerDriver {
    override val id: String = "graphics"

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
                arguments = GraphicsArguments(containerId, annotations[VULKAN_DRIVER_ANNOTATION]),
                name = "graphics:$containerId",
            ),
        )
    }

    private companion object {
        const val ANNOTATION = "dev.asl.graphics"
        const val VULKAN_DRIVER_ANNOTATION = "dev.asl.graphics.vulkan-driver"
        val ROLE_KEY = RoleKey("graphics")
    }
}
