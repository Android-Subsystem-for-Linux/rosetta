package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.ProcessList as ProcessSnapshot
import kotlinx.parcelize.Parcelize

@Parcelize
data class ProcessList(val snapshot: ProcessSnapshot) : Parcelable
