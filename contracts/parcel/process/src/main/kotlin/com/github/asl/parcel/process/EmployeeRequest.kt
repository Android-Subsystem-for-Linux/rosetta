package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** An Employee to create: its fixed type, its arguments, and an optional unique name. */
@Parcelize
data class EmployeeRequest(
    val type: EmployeeType,
    val arguments: Parcelable,
    val name: String? = null,
) : Parcelable
