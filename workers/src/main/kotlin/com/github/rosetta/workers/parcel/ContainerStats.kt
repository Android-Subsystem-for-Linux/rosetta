package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.ContainerStatsSnapshot
import kotlinx.parcelize.Parcelize

@Parcelize
data class ContainerStats(val snapshot: ContainerStatsSnapshot) : Parcelable
