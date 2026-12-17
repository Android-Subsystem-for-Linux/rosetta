package com.github.asl.parcel.process

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** An Employee to create: its fixed trade, the trade's arguments, and an optional unique name. */
@Parcelize
data class EmployeeRequest(
    val trade: TradeKey,
    val arguments: Parcelable,
    val name: String? = null,
) : Parcelable
