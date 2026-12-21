package com.github.asl.sys.audio

import com.github.asl.parcel.process.TradeKey
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class AudioDriver : ContainerDriver {
    override val id: String = "audio"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = when (val raw = annotations[ANNOTATION]) {
        "true" -> DriverPlan.SharedSingleton(TRADE_KEY)
        "false", null -> null
        else -> throw IllegalArgumentException("Invalid $ANNOTATION value: $raw")
    }

    private companion object {
        const val ANNOTATION = "dev.asl.audio"
        val TRADE_KEY = TradeKey("audio")
    }
}
