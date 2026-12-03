package com.github.rosetta.arch.parcel

import android.os.IBinder
import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerConnection(val description: WorkerDescription, val roleEndpoint: IBinder) :
    Parcelable
