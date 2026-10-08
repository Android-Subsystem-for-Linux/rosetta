package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class ContainerInfo(
    val containerId: String,
    val state: Int,
    val exitCode: Int,
    val sentryId: SystemId?,
) : Parcelable {
    companion object {
        const val STATE_CREATING = 0
        const val STATE_CREATED = 1
        const val STATE_RUNNING = 2
        const val STATE_PAUSED = 3
        const val STATE_STOPPED = 4
    }
}
