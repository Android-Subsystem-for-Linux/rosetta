package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

@Parcelize
@Serializable
data class WorkerId(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
