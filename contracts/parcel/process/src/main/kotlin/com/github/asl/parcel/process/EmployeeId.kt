package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

@Parcelize
@Serializable
data class EmployeeId(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
