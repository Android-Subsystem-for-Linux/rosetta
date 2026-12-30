package com.github.asl.container

import com.github.asl.parcel.process.EmployeeType

/** Base [ContainerDriver] for optional features backed by a single shared [EmployeeType] Employee. */
abstract class SingletonContainerDriver(
    final override val id: String,
    private val allowSubcontainer: Boolean = false,
    private val annotation: String = "${ContainerAnnotations.PREFIX}$id",
    private val type: EmployeeType = EmployeeType(id),
) : ContainerDriver {
    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = if (
        ContainerDriver.requireEnabled(annotations, annotation, isSubcontainer, allowSubcontainer)
    ) {
        DriverPlan.SharedSingleton(type)
    } else {
        null
    }
}
