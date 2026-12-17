package com.github.asl.process.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** A connected Employee: its identity for binding and adoption, and its trade endpoint. */
@Parcelize
data class SpawnedEmployee(val employee: EmployeeRef, val endpoint: IBinder) : Parcelable {
    val id get() = employee.id
}
