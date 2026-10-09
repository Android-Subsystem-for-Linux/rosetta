package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class RoleKey(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
