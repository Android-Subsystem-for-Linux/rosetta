package com.github.asl.container

import com.github.asl.parcel.process.RoleKey

/** Base [ContainerDriver] for optional features backed by a single shared [RoleKey] Employee. */
abstract class SingletonContainerDriver(
    final override val id: String,
    private val allowSubcontainer: Boolean = false,
    private val annotation: String = "dev.asl.$id",
    private val roleKey: RoleKey = RoleKey(id),
) : ContainerDriver {
    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = if (
        ContainerDriver.requireEnabled(annotations, annotation, isSubcontainer, allowSubcontainer)
    ) {
        DriverPlan.SharedSingleton(roleKey)
    } else {
        null
    }
}
