package com.github.asl.sys.camera

import com.github.asl.parcel.process.TradeKey
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CameraDriver : ContainerDriver {
    override val id: String = "camera"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = when (val raw = annotations[ANNOTATION]) {
        "true" -> {
            require(!isSubcontainer) { "Subcontainers cannot enable $ANNOTATION" }
            DriverPlan.SharedSingleton(TRADE_KEY)
        }

        "false", null -> null

        else -> throw IllegalArgumentException("Invalid $ANNOTATION value: $raw")
    }

    private companion object {
        const val ANNOTATION = "dev.asl.camera"
        val TRADE_KEY = TradeKey("camera")
    }
}
