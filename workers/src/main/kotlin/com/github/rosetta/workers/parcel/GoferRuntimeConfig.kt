package com.github.rosetta.workers.parcel
import android.os.Parcelable
import kotlinx.parcelize.Parcelize
@Parcelize
data class GoferRuntimeConfig(val dbFile: String) : Parcelable
