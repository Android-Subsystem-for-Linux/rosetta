package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryState(val state: Int, val exitCode: Int, val logicalCapacity: Long) : Parcelable
