package com.github.asl.process

import com.github.asl.parcel.process.EmployeeLaunch

/** Immutable birth metadata of the single Employee hosted in this `:employeeN` process. */
class EmployeeBirth internal constructor(
    internal val slotComponent: String,
    internal val launch: EmployeeLaunch,
    internal val launchPolicy: EmployeeLaunchPolicy<*>,
)
