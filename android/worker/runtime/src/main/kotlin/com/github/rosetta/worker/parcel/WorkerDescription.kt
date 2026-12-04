package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerDescription(
    val launch: WorkerLaunch,
    val instanceToken: String,
    val pid: Int,
    val uid: Int,
) : Parcelable
