package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerLaunch(val id: WorkerId, val role: RoleKey, val arguments: Parcelable) :
    Parcelable
