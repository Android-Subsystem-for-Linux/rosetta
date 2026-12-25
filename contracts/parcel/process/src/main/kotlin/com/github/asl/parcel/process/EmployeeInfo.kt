package com.github.asl.parcel.process

import android.os.Parcelable
import android.system.OsConstants
import kotlinx.parcelize.Parcelize

@Parcelize
data class EmployeeInfo(
    val id: EmployeeId,
    val type: EmployeeType,
    val name: String?,
    val parent: EmployeeId?,
    val component: String?,
    val state: ProcessState,
    val pid: Int?,
    val uid: Int?,
    val exitCode: Int?,
) : Parcelable {
    companion object {
        /** The exit code of an Employee whose process died before it reported one. */
        val KILLED_EXIT_CODE = 128 + OsConstants.SIGKILL
    }
}
