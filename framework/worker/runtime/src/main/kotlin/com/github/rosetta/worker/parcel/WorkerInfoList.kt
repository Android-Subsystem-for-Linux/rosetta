package com.github.rosetta.worker.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class WorkerInfoList(val items: List<WorkerInfo>) : Parcelable
