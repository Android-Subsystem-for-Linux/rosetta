package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.MemoryUsageSnapshot
import kotlinx.parcelize.Parcelize

@Parcelize
data class MemoryUsage(val snapshot: MemoryUsageSnapshot) : Parcelable
