package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/** A Worker to create: its fixed role, the role's arguments, and an optional unique name. */
@Parcelize
data class WorkerRequest(val role: RoleKey, val arguments: Parcelable, val name: String? = null) :
    Parcelable
