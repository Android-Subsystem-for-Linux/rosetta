package com.github.asl.process.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class TradeKey(val value: String) : Parcelable {
    init {
        require(value.isNotEmpty())
    }
}
