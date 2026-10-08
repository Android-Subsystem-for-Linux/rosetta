package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class GoferDescription(
    val id: SystemId,
    val processToken: String,
    val ownerSentryId: SystemId,
    val pid: Int,
    val uid: Int,
) : Parcelable
