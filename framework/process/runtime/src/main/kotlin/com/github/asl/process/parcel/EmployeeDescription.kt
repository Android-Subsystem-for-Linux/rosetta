package com.github.asl.process.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeDescription(
    val launch: EmployeeLaunch,
    val instanceToken: String,
    val pid: Int,
    val uid: Int,
) : Parcelable
