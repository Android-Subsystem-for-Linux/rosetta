package com.github.asl.sys.core

import com.github.asl.parcel.process.TradeKey

/** Base [ContainerDriver] for optional features backed by a single shared [TradeKey] Employee. */
abstract class SingletonContainerDriver(
    final override val id: String,
    private val allowSubcontainer: Boolean = false,
    private val annotation: String = "dev.asl.$id",
    private val tradeKey: TradeKey = TradeKey(id),
) : ContainerDriver {
    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = if (
        ContainerDriver.requireEnabled(annotations, annotation, isSubcontainer, allowSubcontainer)
    ) {
        DriverPlan.SharedSingleton(tradeKey)
    } else {
        null
    }
}
