package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerInfo(
    val workerId: String,
    val slot: Int,
    val role: String,
    val containerId: String?,
    val pid: Int,
    val state: Int,
    val uid: Int,
    val instanceId: String,
    val processKind: String,
) : Parcelable {
    companion object {
        const val STATE_STARTING = 0
        const val STATE_READY = 1
        const val STATE_DEAD = 2
    }
}
