package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/** Generic single-string role argument shared across decoupled framework modules. */
@Parcelize
@Serializable
data class StringArgument(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
