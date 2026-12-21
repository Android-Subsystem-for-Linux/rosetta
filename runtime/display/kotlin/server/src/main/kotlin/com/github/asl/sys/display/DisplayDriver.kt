package com.github.asl.sys.display

import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.TradeKey
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class DisplayDriver : ContainerDriver {
    override val id: String = "display"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? {
        val driverPath = annotations[VULKAN_DRIVER_ANNOTATION]
        val enabled = when (val raw = annotations[ANNOTATION]) {
            "true" -> true
            "false", null -> false
            else -> throw IllegalArgumentException("Invalid $ANNOTATION value: $raw")
        }
        if (!enabled) {
            require(driverPath == null) {
                "$VULKAN_DRIVER_ANNOTATION requires $ANNOTATION=true"
            }
            return null
        }
        require(!isSubcontainer) { "Subcontainers cannot enable $ANNOTATION" }
        return DriverPlan.PerContainer(
            EmployeeRequest(
                trade = TRADE_KEY,
                arguments = DisplayArguments(containerId, driverPath),
                name = "display:$containerId",
            ),
        )
    }

    private companion object {
        const val ANNOTATION = "dev.asl.display"
        const val VULKAN_DRIVER_ANNOTATION = "dev.asl.display.vulkan-driver"
        val TRADE_KEY = TradeKey("display")
    }
}
