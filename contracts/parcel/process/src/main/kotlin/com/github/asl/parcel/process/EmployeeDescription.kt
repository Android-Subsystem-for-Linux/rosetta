package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeDescription(
    val launch: EmployeeLaunch,
    val instanceToken: String,
    val pid: Int,
    val uid: Int,
) : Parcelable
