package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeType(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
