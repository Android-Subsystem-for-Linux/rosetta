package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerIdentity(
    val workerId: String,
    val requestId: String,
    val containerId: String,
    val role: String,
    val pid: Int,
    val uid: Int,
    val instanceId: String,
) : Parcelable
