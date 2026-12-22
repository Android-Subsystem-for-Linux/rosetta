package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** An Employee to create: its fixed role, the role's arguments, and an optional unique name. */
@Parcelize
data class EmployeeRequest(
    val role: RoleKey,
    val arguments: Parcelable,
    val name: String? = null,
) : Parcelable
