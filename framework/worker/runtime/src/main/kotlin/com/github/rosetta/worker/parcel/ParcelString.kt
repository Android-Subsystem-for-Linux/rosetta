package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class ParcelString(val value: String) : Parcelable
