package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeLaunch(val id: EmployeeId, val role: RoleKey, val arguments: Parcelable) :
    Parcelable
