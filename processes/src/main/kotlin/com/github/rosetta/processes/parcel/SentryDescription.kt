package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryDescription(
    val id: SystemId,
    val processToken: String,
    val containerId: String,
    val pid: Int,
    val uid: Int,
) : Parcelable
