package com.github.asl.parcel.process

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** A connected Employee: its identity for binding and adoption, and its service endpoint. */
@Parcelize
data class SpawnedEmployee(val employee: EmployeeRef, val endpoint: IBinder) : Parcelable {
    val id get() = employee.id
}
