package com.github.asl.process.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/**
 * A named Employee with the launch it was born with; for a named top-level Employee, endpoint is
 * null after it died until it is stopped.
 */
@Parcelize
data class NamedEmployee(
    val info: EmployeeInfo,
    val launch: EmployeeLaunch,
    val endpoint: IBinder?,
) : Parcelable
