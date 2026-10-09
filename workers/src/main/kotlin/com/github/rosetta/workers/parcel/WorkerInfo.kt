package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerInfo(
    val id: WorkerId,
    val role: RoleKey,
    val component: String?,
    val state: ProcessState,
    val containerId: String?,
    val ownerSentryId: WorkerId?,
    val pid: Int?,
    val uid: Int?,
    val usage: ExecutorUsage?,
) : Parcelable
