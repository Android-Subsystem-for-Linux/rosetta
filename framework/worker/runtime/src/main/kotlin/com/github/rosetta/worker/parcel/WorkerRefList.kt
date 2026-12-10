package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerRefList(val items: List<WorkerRef>) : Parcelable
