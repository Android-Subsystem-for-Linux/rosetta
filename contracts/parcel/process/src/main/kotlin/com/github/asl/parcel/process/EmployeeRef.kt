package com.github.asl.parcel.process

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeRef(
    val launch: EmployeeLaunch,
    val component: String,
    val instanceToken: String,
    val binder: IBinder,
) : Parcelable {
    val id get() = launch.id
}
