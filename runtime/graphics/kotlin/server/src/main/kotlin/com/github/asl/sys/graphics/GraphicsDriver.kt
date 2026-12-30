package com.github.asl.sys.graphics

import com.github.asl.container.ContainerAnnotations
import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.parcel.process.EmployeeRequest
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
                key = ContainerAnnotations.GRAPHICS,
                isSubcontainer = isSubcontainer,
                companionKey = ContainerAnnotations.GRAPHICS_VULKAN_DRIVER,
            )
        ) {
            return null
        }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                type = GraphicsService.TYPE,
                arguments = GraphicsArguments(
                    containerId,
                    annotations[ContainerAnnotations.GRAPHICS_VULKAN_DRIVER],
                ),
                name = "graphics:$containerId",
            ),
        )
    }
}
