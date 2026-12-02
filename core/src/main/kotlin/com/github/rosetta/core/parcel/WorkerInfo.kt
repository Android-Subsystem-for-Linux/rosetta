package com.github.rosetta.core.parcel

import android.os.Parcelable
import android.system.OsConstants
import com.github.rosetta.spi.parcel.RoleKey
import com.github.rosetta.spi.parcel.WorkerId
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerInfo(
    val id: WorkerId,
    val role: RoleKey,
    val name: String?,
    val parent: WorkerId?,
    val component: String?,
    val state: ProcessState,
    val pid: Int?,
    val uid: Int?,
    val exitCode: Int?,
) : Parcelable {
    companion object {
        /** The exit code of a Worker whose process died before it reported one. */
        val KILLED_EXIT_CODE = 128 + OsConstants.SIGKILL
    }
}
