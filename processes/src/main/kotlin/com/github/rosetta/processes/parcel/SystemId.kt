package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SystemId(val value: String) : Parcelable
