package com.github.asl.sys.codec

import com.github.asl.parcel.process.TradeKey
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CodecDriver : ContainerDriver {
    override val id: String = "codec"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = when (val raw = annotations[ANNOTATION]) {
        "true" -> {
            require(!isSubcontainer) { "Subcontainers cannot enable $ANNOTATION" }
            DriverPlan.SharedSingleton(TRADE_KEY, optional = false)
        }

        "false" -> null

        null -> if (!isSubcontainer && annotations[DISPLAY_ANNOTATION] == "true") {
            DriverPlan.SharedSingleton(TRADE_KEY, optional = true)
        } else {
            null
        }

        else -> throw IllegalArgumentException("Invalid $ANNOTATION value: $raw")
    }

    private companion object {
        const val ANNOTATION = "dev.asl.codec"
        const val DISPLAY_ANNOTATION = "dev.asl.display"
        val TRADE_KEY = TradeKey("codec")
    }
}
