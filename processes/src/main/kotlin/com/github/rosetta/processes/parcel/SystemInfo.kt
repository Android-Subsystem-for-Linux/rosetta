package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SystemInfo(
    val id: SystemId,
    val role: SystemRole,
    val component: String?,
    val state: ProcessState,
    val containerId: String?,
    val ownerSentryId: SystemId?,
    val pid: Int?,
    val uid: Int?,
) : Parcelable
